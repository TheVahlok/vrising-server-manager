use std::{
    io::{self, Read, Write},
    net::TcpStream,
    time::Duration,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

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

fn receive(stream: &mut TcpStream) -> io::Result<(i32, i32)> {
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
    ))
}

pub fn shutdown(port: u16, password: &str) -> io::Result<()> {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    send(&mut stream, 1, 3, password)?;
    let mut auth = receive(&mut stream)?;
    if auth == (1, 0) {
        auth = receive(&mut stream)?;
    }
    if auth != (1, 2) {
        return Err(io::Error::other("RCON rechazó la autenticación."));
    }
    send(
        &mut stream,
        2,
        2,
        "shutdown 0 Apagado solicitado desde el panel",
    )?;
    Ok(())
}
