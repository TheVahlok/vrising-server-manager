use std::{
    io::{self, Read, Write},
    net::TcpStream,
    time::Duration,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

const PACKET_ID_AUTH: i32 = 1;
const PACKET_ID_COMMAND: i32 = 10;
const PACKET_ID_BARRIER: i32 = 11;

pub fn password() -> io::Result<String> {
    let mut bytes = [0u8; 24];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(
            "Windows no pudo generar la contraseña local de RCON.",
        ));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn send(stream: &mut TcpStream, id: i32, kind: i32, body: &str) -> io::Result<()> {
    let len = (body.len() + 10) as u32;
    let mut packet = Vec::with_capacity(len as usize + 4);
    packet.extend_from_slice(&len.to_le_bytes());
    packet.extend_from_slice(&id.to_le_bytes());
    packet.extend_from_slice(&kind.to_le_bytes());
    packet.extend_from_slice(body.as_bytes());
    packet.extend_from_slice(&[0, 0]);
    stream.write_all(&packet)
}

fn receive(stream: &mut TcpStream) -> io::Result<(i32, i32, Vec<u8>)> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if !(10..=1024 * 1024).contains(&size) {
        return Err(io::Error::other("Respuesta de RCON inválida."));
    }
    let mut packet = vec![0; size];
    stream.read_exact(&mut packet)?;
    Ok((
        i32::from_le_bytes(packet[..4].try_into().unwrap()),
        i32::from_le_bytes(packet[4..8].try_into().unwrap()),
        packet[8..size - 2].to_vec(),
    ))
}

fn connect_authenticated(port: u16, password: &str, timeout: Duration) -> io::Result<TcpStream> {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, timeout.min(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let _ = stream.set_nodelay(true);
    send(&mut stream, PACKET_ID_AUTH, 3, password)?;
    // Source RCON servers often send an empty kind=0 packet before the kind=2 auth reply.
    for _ in 0..4 {
        let (id, kind, _) = match receive(&mut stream) {
            Ok(packet) => packet,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "RCON cerró la conexión al autenticar (contraseña incorrecta o servicio cerrado).",
                ));
            }
            Err(error) => return Err(error),
        };
        if id == -1 || (kind == 2 && id != PACKET_ID_AUTH) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "RCON rechazó la autenticación.",
            ));
        }
        if kind == 2 {
            return Ok(stream);
        }
    }
    Err(io::Error::other(
        "Respuesta de autenticación RCON inesperada.",
    ))
}

pub fn shutdown(port: u16, password: &str) -> io::Result<()> {
    let mut stream = connect_authenticated(port, password, Duration::from_secs(3))?;
    // `shutdown 0` closes the game immediately (saving on exit), so it may close TCP before replying.
    send(
        &mut stream,
        PACKET_ID_COMMAND,
        2,
        "shutdown 0 Apagado solicitado desde el panel",
    )
}

/// Runs a local RCON command and confirms it was processed before returning its output.
///
/// Some commands (`announce`) may not produce a response body. We also pipeline the harmless
/// read-only `version` command with a separate packet id: because TCP is ordered, receiving
/// the barrier reply proves our command was already read and executed by the server.
#[cfg(test)]
fn command(port: u16, password: &str, command_text: &str) -> io::Result<String> {
    command_with_timeout(port, password, command_text, Duration::from_millis(2200))
}

fn command_with_timeout(
    port: u16,
    password: &str,
    command_text: &str,
    timeout: Duration,
) -> io::Result<String> {
    if command_text.trim().is_empty() || command_text.contains(['\r', '\n', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Comando RCON inválido.",
        ));
    }
    let mut stream = connect_authenticated(port, password, timeout)?;
    send(&mut stream, PACKET_ID_COMMAND, 2, command_text)?;
    send(&mut stream, PACKET_ID_BARRIER, 2, "version")?;
    for _ in 0..24 {
        match receive(&mut stream) {
            Ok((id, kind, body)) => {
                if id == -1 {
                    return Err(io::Error::other("RCON rechazó el comando."));
                }
                if kind != 0 {
                    continue;
                }
                if id == PACKET_ID_COMMAND {
                    return Ok(String::from_utf8_lossy(&body).trim().to_owned());
                }
                if id == PACKET_ID_BARRIER {
                    return Ok(String::new());
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "El servidor no confirmó el comando RCON a tiempo.",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(io::Error::other(
                    "RCON cerró la conexión antes de confirmar el comando.",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("Respuesta de RCON inesperada."))
}

/// Live RCON verification: TCP connect on loopback + real authentication + `version` round-trip.
pub fn check(port: u16, password: &str) -> io::Result<()> {
    command_with_timeout(port, password, "version", Duration::from_millis(1400)).map(|_| ())
}

pub fn announce(port: u16, password: &str, message: &str) -> io::Result<()> {
    announce_with_timeout(port, password, message, Duration::from_millis(2200))
}

pub fn announce_with_timeout(
    port: u16,
    password: &str,
    message: &str,
    timeout: Duration,
) -> io::Result<()> {
    // Plain `announce <text>` per official docs (no quoting needed; strip control chars/quotes).
    let clean: String = message
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(180)
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "El aviso para jugadores está vacío.",
        ));
    }
    command_with_timeout(port, password, &format!("announce {clean}"), timeout).map(|_| ())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    pub(crate) struct MockOpts {
        pub password: String,
        pub port: Option<u16>,
        pub reply_to_command: bool,
        pub extra_auth_empty: bool,
        pub reject_password: bool,
        pub close_on_shutdown: bool,
        pub on_shutdown: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl Default for MockOpts {
        fn default() -> Self {
            Self {
                password: String::new(),
                port: None,
                reply_to_command: true,
                extra_auth_empty: false,
                reject_password: false,
                close_on_shutdown: false,
                on_shutdown: None,
            }
        }
    }

    pub(crate) struct MockHandle {
        pub port: u16,
        pub commands: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for MockHandle {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    pub(crate) fn spawn_mock(opts: MockOpts) -> MockHandle {
        let password = if opts.password.is_empty() {
            "pw".to_owned()
        } else {
            opts.password
        };
        let bind_port = opts.port.unwrap_or(0);
        let listener = std::net::TcpListener::bind(("127.0.0.1", bind_port)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let commands_thread = Arc::clone(&commands);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_thread.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                if stop_thread.load(Ordering::Relaxed) {
                    break;
                }
                // On Windows accepted sockets inherit nonblocking mode from the listener.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut authed = false;
                loop {
                    match receive(&mut stream) {
                        Ok((_id, kind, body)) => {
                            let text = String::from_utf8_lossy(&body).into_owned();
                            if kind == 3 {
                                if opts.reject_password || text != password {
                                    let _ = send(&mut stream, -1, 2, "");
                                    break;
                                }
                                authed = true;
                                if opts.extra_auth_empty {
                                    let _ = send(&mut stream, 1, 0, "");
                                }
                                if send(&mut stream, 1, 2, "").is_err() {
                                    break;
                                }
                            } else if kind == 2 && authed {
                                commands_thread.lock().unwrap().push(text.clone());
                                if opts.close_on_shutdown && text.starts_with("shutdown ") {
                                    if let Some(cb) = &opts.on_shutdown {
                                        cb();
                                    }
                                    break;
                                }
                                if _id == PACKET_ID_BARRIER {
                                    if send(&mut stream, _id, 0, "1.1.0").is_err() {
                                        break;
                                    }
                                } else if opts.reply_to_command
                                    && send(&mut stream, _id, 0, "ok").is_err()
                                {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        });
        MockHandle {
            port,
            commands,
            stop,
            handle: Some(handle),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    #[test]
    fn auth_with_leading_empty_packet_and_direct_reply_works() {
        let server = spawn_mock(MockOpts {
            password: "clave-local".into(),
            extra_auth_empty: true,
            reply_to_command: true,
            ..Default::default()
        });
        let reply = command(server.port, "clave-local", "help").unwrap();
        assert_eq!(reply, "ok");
        assert_eq!(
            server.commands.lock().unwrap().as_slice(),
            &["help".to_string(), "version".to_string()]
        );
    }

    #[test]
    fn announce_is_verified_through_version_barrier_when_command_has_no_reply() {
        let server = spawn_mock(MockOpts {
            reply_to_command: false,
            ..Default::default()
        });
        announce(server.port, "pw", "Aviso inicial: se apaga en 2 horas").unwrap();
        let seen = server.commands.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "announce Aviso inicial: se apaga en 2 horas".to_string(),
                "version".to_string()
            ]
        );
    }

    #[test]
    fn rejects_bad_password_and_sanitizes_announce_payload() {
        let rejecting = spawn_mock(MockOpts {
            password: "correcta".into(),
            reject_password: true,
            reply_to_command: true,
            ..Default::default()
        });
        let error = announce(rejecting.port, "incorrecta", "hola").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);

        let server = spawn_mock(MockOpts {
            reply_to_command: true,
            ..Default::default()
        });
        let dirty = format!("linea1\nlinea2\" \"{}\r\n", "x".repeat(300));
        announce(server.port, "pw", &dirty).unwrap();
        let seen = server.commands.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let cmd = &seen[0];
        assert!(cmd.starts_with("announce "));
        assert!(!cmd.contains('\n') && !cmd.contains('\r') && !cmd.contains('"'));
        assert!(cmd.chars().count() <= 9 + 180);
        assert!(command(server.port, "pw", "announce a\nannounce b").is_err());
    }

    #[test]
    fn times_out_cleanly_if_server_never_confirms() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut size = [0; 4];
            let _ = stream.read_exact(&mut size);
            let len = u32::from_le_bytes(size) as usize;
            let mut buf = vec![0; len];
            let _ = stream.read_exact(&mut buf);
            let _ = send(&mut stream, 1, 2, ""); // auth ok, then stay silent
            std::thread::sleep(Duration::from_millis(700));
        });
        let start = std::time::Instant::now();
        let error =
            announce_with_timeout(port, "pw", "aviso", Duration::from_millis(300)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));
        handle.join().unwrap();
    }

    #[test]
    fn shutdown_sends_command_without_waiting_for_reply() {
        let server = spawn_mock(MockOpts {
            extra_auth_empty: true,
            close_on_shutdown: true,
            ..Default::default()
        });
        shutdown(server.port, "pw").unwrap();
        assert_eq!(
            server.commands.lock().unwrap().as_slice(),
            &["shutdown 0 Apagado solicitado desde el panel".to_string()]
        );
    }
}
