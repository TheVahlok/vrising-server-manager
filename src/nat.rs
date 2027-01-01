use crate::manager::Result;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    time::{Duration, Instant},
};

// STUN message format per RFC 8489 (Binding Success Response, XOR-MAPPED-ADDRESS IPv4).
// CGNAT shared address space 100.64.0.0/10 per RFC 6598.
const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_RESPONSE: u16 = 0x0101;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const MAPPED_ADDRESS: u16 = 0x0001;
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(1500);

// Read-only public STUN services used to observe the NAT-mapped IPv4 of an ephemeral socket.
// They never probe the game/query ports and never prove inbound reachability.
pub const DEFAULT_STUN_SERVERS: [(&str, u16); 2] =
    [("stun.l.google.com", 19302), ("stun.cloudflare.com", 3478)];

#[derive(Serialize)]
pub struct StunObservation {
    pub ip: Ipv4Addr,
    pub mapped_port: u16,
    pub local_ephemeral_port: u16,
    pub server: String,
}

#[derive(Serialize)]
pub struct NatAssessment {
    pub code: &'static str,
    pub message: String,
}

fn is_cgnat_range(ip: Ipv4Addr) -> bool {
    // 100.64.0.0/10 (100.64.0.0 - 100.127.255.255)
    u32::from(ip) & 0xFFC0_0000 == 0x6440_0000
}

pub fn classify_nat(observed: Option<Ipv4Addr>, wan: Option<Ipv4Addr>) -> NatAssessment {
    if wan.is_some_and(is_cgnat_range) || observed.is_some_and(is_cgnat_range) {
        return NatAssessment {
            code: "cgnat_suspected",
            message: "Indicio fuerte de CGNAT (rango 100.64.0.0/10 en la WAN del router o en la IP vista por STUN). Las conexiones UDP entrantes pueden requerir túnel o VPN; esto no prueba el estado de puertos concretos.".into(),
        };
    }
    match (wan, observed) {
        (None, Some(_)) => NatAssessment {
            code: "wan_unknown",
            message: "Sin la IPv4 WAN del router, la comparación con NAT del gestor queda indeterminada: no se confirma ni descarta CGNAT o doble NAT.".into(),
        },
        (None, None) => NatAssessment {
            code: "wan_unknown",
            message: "Sin IP observada por STUN ni IPv4 WAN del router, no se puede clasificar CGNAT.".into(),
        },
        (Some(wan_ip), None) => NatAssessment {
            code: "stun_unavailable",
            message: format!("WAN del router: {wan_ip}, pero STUN no devolvió una IP pública válida; comparación indeterminada."),
        },
        (Some(wan_ip), Some(observed_ip)) if wan_ip != observed_ip => {
            if wan_ip.is_private() || wan_ip.is_link_local() {
                NatAssessment {
                    code: "upstream_nat",
                    message: format!("La IP WAN manual ({wan_ip}) es privada y difiere de la IP observada por STUN ({observed_ip}): indicio de NAT aguas arriba (otro router o CGNAT). No confirma acceso público."),
                }
            } else {
                NatAssessment {
                    code: "egress_differs",
                    message: format!("La IP WAN manual del router ({wan_ip}) difiere de la IP observada por STUN ({observed_ip}): puede indicar NAT aguas arriba/doble NAT, o explicarse por VPN, varias WAN o datos desactualizados. Comparación orientativa, no prueba conectividad."),
                }
            }
        }
        (Some(wan_ip), Some(_)) => NatAssessment {
            code: "wan_matches_observed",
            message: format!("La IP WAN del router coincide con la IP observada ({wan_ip}), pero esto NO garantiza acceso público UDP (puede haber firewall, filtrado entrante o NAT por puerto)."),
        },
    }
}

fn random_transaction_id() -> io::Result<[u8; 12]> {
    let hex = crate::rcon::password()?;
    let mut id = [0u8; 12];
    for (index, chunk) in hex.as_bytes()[..24].as_chunks::<2>().0.iter().enumerate() {
        id[index] = (hex_val(chunk[0]) << 4) | hex_val(chunk[1]);
    }
    Ok(id)
}

fn hex_val(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        _ => 0,
    }
}

fn binding_request(id: &[u8; 12]) -> [u8; 20] {
    let mut packet = [0u8; 20];
    packet[..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    packet[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    packet[8..20].copy_from_slice(id);
    packet
}

pub fn parse_binding_response(
    packet: &[u8],
    expected_id: &[u8; 12],
) -> io::Result<(Ipv4Addr, u16)> {
    if packet.len() < 20 {
        return Err(io::Error::other("Respuesta STUN demasiado corta."));
    }
    if u16::from_be_bytes([packet[0], packet[1]]) != BINDING_RESPONSE {
        return Err(io::Error::other(
            "No es una Binding Success Response de STUN.",
        ));
    }
    if u32::from_be_bytes(packet[4..8].try_into().unwrap()) != STUN_MAGIC_COOKIE {
        return Err(io::Error::other("Cookie mágica de STUN inválida."));
    }
    if &packet[8..20] != expected_id {
        return Err(io::Error::other("Transaction ID de STUN no coincide."));
    }
    let declared_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if declared_len != packet.len() - 20 {
        return Err(io::Error::other("Longitud de mensaje STUN inconsistente."));
    }
    let cookie = STUN_MAGIC_COOKIE.to_be_bytes();
    let mut mapped_fallback = None;
    let mut offset = 20;
    while offset < packet.len() {
        if offset + 4 > packet.len() {
            return Err(io::Error::other("Atributo STUN truncado."));
        }
        let kind = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let len = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        let next = offset + 4 + ((len + 3) & !3);
        if next > packet.len() {
            return Err(io::Error::other("Atributo STUN excede el mensaje."));
        }
        let value = &packet[offset + 4..offset + 4 + len];
        if len == 8 && value[1] == 1 {
            let port = u16::from_be_bytes([value[2], value[3]]);
            let bytes = [value[4], value[5], value[6], value[7]];
            if kind == XOR_MAPPED_ADDRESS {
                let ip = Ipv4Addr::new(
                    bytes[0] ^ cookie[0],
                    bytes[1] ^ cookie[1],
                    bytes[2] ^ cookie[2],
                    bytes[3] ^ cookie[3],
                );
                return Ok((ip, port ^ (STUN_MAGIC_COOKIE >> 16) as u16));
            }
            if kind == MAPPED_ADDRESS {
                mapped_fallback = Some((Ipv4Addr::from(bytes), port));
            }
        }
        offset = next;
    }
    mapped_fallback.ok_or_else(|| io::Error::other("STUN no devolvió IPv4 mapeada."))
}

fn query_stun_socket(
    socket: &UdpSocket,
    server: SocketAddr,
    timeout: Duration,
) -> io::Result<(Ipv4Addr, u16)> {
    let id = random_transaction_id()?;
    let request = binding_request(&id);
    socket.send_to(&request, server)?;
    let deadline = Instant::now() + timeout;
    let mut buffer = [0u8; 2048];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Tiempo de espera STUN agotado.",
            ));
        }
        socket.set_read_timeout(Some(remaining))?;
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if from != server {
                    continue;
                }
                if let Ok(address) = parse_binding_response(&buffer[..len], &id) {
                    return Ok(address);
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::Interrupted =>
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Tiempo de espera STUN agotado.",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
}

pub fn observe_public_ipv4() -> Result<StunObservation> {
    let mut last_error: Option<io::Error> = None;
    for (host, port) in DEFAULT_STUN_SERVERS {
        let addresses: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map(|iter| iter.filter(|addr| addr.is_ipv4()).collect())
            .unwrap_or_default();
        let Some(&server) = addresses.first() else {
            last_error = Some(io::Error::other(format!("No se resolvió {host} en IPv4.")));
            continue;
        };
        let socket = match UdpSocket::bind(("0.0.0.0", 0)) {
            Ok(socket) => socket,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        let local_port = socket.local_addr().map(|addr| addr.port()).unwrap_or(0);
        match query_stun_socket(&socket, server, DEFAULT_TIMEOUT) {
            Ok((ip, mapped_port)) => {
                return Ok(StunObservation {
                    ip,
                    mapped_port,
                    local_ephemeral_port: local_port,
                    server: format!("{host}:{port}"),
                });
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::other("STUN no respondió."))
        .into())
}

pub fn parse_manual_wan(input: Option<&str>) -> Result<Option<Ipv4Addr>> {
    let raw = input.unwrap_or("").trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let ip: Ipv4Addr = raw
        .parse()
        .map_err(|_| io::Error::other("La IP WAN del router debe ser una IPv4 válida."))?;
    Ok(Some(ip))
}

pub fn local_port_report(port: u16, role: &str, running: bool) -> Value {
    if port == 0 {
        return json!({
            "role": role, "port": port, "localState": "unconfigured",
            "message": "Puerto sin configurar (0). Revisá la configuración de puertos de la instancia."
        });
    }
    if running {
        return json!({
            "role": role, "port": port, "localState": "instance_running",
            "message": "Instancia activa localmente; un bind local o su presencia no prueba accesibilidad desde Internet."
        });
    }
    let free = UdpSocket::bind(("0.0.0.0", port)).is_ok();
    json!({
        "role": role, "port": port,
        "localState": if free { "free_locally" } else { "unavailable_locally" },
        "message": if free {
            "Puerto UDP libre localmente con la instancia detenida. Esta verificación local NO prueba accesibilidad desde Internet."
        } else {
            "Puerto UDP no disponible localmente al intentar abrirlo (puede estar en uso o bloqueado). Verificación sólo local, no prueba acceso desde Internet."
        }
    })
}

pub fn a2s_info_probe(host: &str, port: u16, timeout: Duration) -> Result<Value> {
    let host = host.trim();
    if host.is_empty() || host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) || port == 0
    {
        return Err(io::Error::other("Host o puerto de consulta inválido.").into());
    }
    let addresses: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    let target = addresses
        .iter()
        .copied()
        .find(|addr| addr.is_ipv4())
        .or_else(|| addresses.first().copied())
        .ok_or_else(|| io::Error::other("No se pudo resolver el host de consulta."))?;
    let bind_addr = if target.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind_addr)?;
    socket.connect(target)?;
    let base: Vec<u8> = [0xFF, 0xFF, 0xFF, 0xFF, 0x54]
        .into_iter()
        .chain(b"Source Engine Query\0".iter().copied())
        .collect();
    let mut request = base.clone();
    socket.send(&request)?; // Initial send only; resends happen exclusively on challenge packets.
    let deadline = Instant::now() + timeout;
    let mut challenges = 0;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(remaining))?;
        let received = match socket.recv(&mut buf) {
            Ok(len) => len,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let packet = &buf[..received];
        if packet.len() < 5 || packet[..4] != [0xFF, 0xFF, 0xFF, 0xFF] {
            continue;
        }
        match packet[4] {
            0x41 if packet.len() >= 9 && challenges < 2 => {
                // Steam challenge handshake: append 4-byte challenge to A2S_INFO and retry.
                challenges += 1;
                request = base.clone();
                request.extend_from_slice(&packet[5..9]);
                socket.send(&request)?;
            }
            0x49 if packet.len() >= 7 => {
                let name_bytes = &packet[6..packet.len().min(262)];
                let end = name_bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .ok_or_else(|| io::Error::other("Respuesta A2S_INFO incompleta."))?;
                let name = String::from_utf8_lossy(&name_bytes[..end])
                    .trim()
                    .to_owned();
                return Ok(json!({
                    "scope": "query",
                    "reachable": true,
                    "serverName": name,
                    "message": "El puerto de consulta respondió A2S_INFO (Steam ServerInfo). Esto verifica SÓLO el puerto de consulta desde la red donde ejecutaste la sonda; no prueba el puerto de juego."
                }));
            }
            _ => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "Sin respuesta A2S_INFO dentro del tiempo límite en el puerto de consulta.",
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn parses_only_verified_ipv4_xor_mapping_and_ignores_bad_packets() {
        let id = [0x11u8; 12];
        let ip = Ipv4Addr::new(203, 0, 113, 44);
        let port: u16 = 51234;
        let cookie = STUN_MAGIC_COOKIE.to_be_bytes();
        let xport = port ^ (STUN_MAGIC_COOKIE >> 16) as u16;
        let mut packet = binding_request(&id).to_vec();
        packet[0..2].copy_from_slice(&BINDING_RESPONSE.to_be_bytes());
        packet[2..4].copy_from_slice(&12u16.to_be_bytes());
        packet.extend_from_slice(&[0x00, 0x20, 0x00, 0x08]);
        packet.extend_from_slice(&[
            0,
            1,
            (xport >> 8) as u8,
            xport as u8,
            ip.octets()[0] ^ cookie[0],
            ip.octets()[1] ^ cookie[1],
            ip.octets()[2] ^ cookie[2],
            ip.octets()[3] ^ cookie[3],
        ]);
        assert_eq!(parse_binding_response(&packet, &id).unwrap(), (ip, port));

        let mut wrong_id = packet.clone();
        wrong_id[8] ^= 0xFF;
        assert!(parse_binding_response(&wrong_id, &id).is_err());
        let mut wrong_cookie = packet.clone();
        wrong_cookie[4] ^= 0xFF;
        assert!(parse_binding_response(&wrong_cookie, &id).is_err());
        let mut wrong_type = packet.clone();
        wrong_type[1] = 0x11;
        assert!(parse_binding_response(&wrong_type, &id).is_err());
        let mut truncated = packet[..30].to_vec();
        assert!(parse_binding_response(&truncated, &id).is_err());
        truncated.clear();
        assert!(parse_binding_response(&truncated, &id).is_err());
    }

    #[test]
    fn loopback_stun_ignores_wrong_transaction_id_and_preserves_ephemeral_distinction() {
        // Loopback-only fixture socket; never contacts real STUN or game servers.
        let server = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let server_addr = server.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (len, client) = server.recv_from(&mut buf).unwrap();
            let mut bad = buf[..len].to_vec();
            bad[0] = 0x01;
            bad[1] = 0x01;
            bad[2] = 0x00;
            bad[3] = 0x00;
            bad[8] ^= 0x55; // wrong transaction id -> client must ignore it
            server.send_to(&bad, client).unwrap();
            // Client will time out its short window because nothing valid follows.
        });

        let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let local_port = socket.local_addr().unwrap().port();
        let started = Instant::now();
        assert!(query_stun_socket(&socket, server_addr, Duration::from_millis(250)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        handle.join().unwrap();

        // Second fixture answers with verified XOR-MAPPED-ADDRESS for a DIFFERENT port.
        let server2 = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        server2
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let addr2 = server2.local_addr().unwrap();
        let handle2 = thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (_len, client) = server2.recv_from(&mut buf).unwrap();
            let id: [u8; 12] = buf[8..20].try_into().unwrap();
            let mut reply = binding_request(&id).to_vec();
            reply[0..2].copy_from_slice(&BINDING_RESPONSE.to_be_bytes());
            reply[2..4].copy_from_slice(&12u16.to_be_bytes());
            let port = 40000u16 ^ (STUN_MAGIC_COOKIE >> 16) as u16;
            let cookie = STUN_MAGIC_COOKIE.to_be_bytes();
            reply.extend_from_slice(&[0, 0x20, 0, 8, 0, 1]);
            reply.extend_from_slice(&port.to_be_bytes());
            reply.extend_from_slice(&[
                198 ^ cookie[0],
                51 ^ cookie[1],
                100 ^ cookie[2],
                9 ^ cookie[3],
            ]);
            server2.send_to(&reply, client).unwrap();
        });
        let (ip, mapped) = query_stun_socket(&socket, addr2, Duration::from_millis(800)).unwrap();
        assert_eq!((ip, mapped), (Ipv4Addr::new(198, 51, 100, 9), 40000));
        assert_ne!(
            mapped, local_port,
            "mapped STUN port is not local game port"
        );
        handle2.join().unwrap();
    }

    #[test]
    fn nat_classification_covers_cgnat_upstream_match_and_unknown_wan() {
        let public: Ipv4Addr = "200.50.60.70".parse().unwrap();
        let wan_cgnat: Ipv4Addr = "100.64.0.5".parse().unwrap();
        let wan_other_cgnat: Ipv4Addr = "100.127.255.254".parse().unwrap();
        assert_eq!(
            classify_nat(Some(public), Some(wan_cgnat)).code,
            "cgnat_suspected"
        );
        assert_eq!(
            classify_nat(Some(public), Some(wan_other_cgnat)).code,
            "cgnat_suspected"
        );
        assert_eq!(
            classify_nat(Some("100.65.1.1".parse().unwrap()), None).code,
            "cgnat_suspected"
        );
        assert_eq!(
            classify_nat(Some("100.63.255.1".parse().unwrap()), Some(public)).code,
            "egress_differs"
        );
        assert_eq!(
            classify_nat(Some(public), Some("200.51.60.71".parse().unwrap())).code,
            "egress_differs"
        );
        assert_eq!(
            classify_nat(Some(public), Some("192.168.1.2".parse().unwrap())).code,
            "upstream_nat"
        );
        assert_eq!(
            classify_nat(Some(public), Some("10.0.0.2".parse().unwrap())).code,
            "upstream_nat"
        );
        assert_eq!(
            classify_nat(Some(public), Some(public)).code,
            "wan_matches_observed"
        );
        assert_eq!(classify_nat(Some(public), None).code, "wan_unknown");
        assert_eq!(classify_nat(None, None).code, "wan_unknown");
        assert!(parse_manual_wan(Some("100.64.1.1")).unwrap().is_some());
        assert!(parse_manual_wan(Some("no-ip")).is_err());
    }

    #[test]
    fn a2s_info_loopback_handles_challenge_success_and_timeout() {
        // Fixture loopback UDP server for Steam A2S_INFO challenge handshake.
        let server = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let base: Vec<u8> = [0xFF, 0xFF, 0xFF, 0xFF, 0x54]
                .into_iter()
                .chain(b"Source Engine Query\0".iter().copied())
                .collect();
            let mut buf = [0u8; 1024];
            // Send invalid packets first; they must NOT trigger extra client sends.
            let (len, client) = server.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..len], base.as_slice());
            for junk in [b"junk".as_slice(), b"\xff\xff", b"\xff\xff\xff\xff\x41\x00"] {
                server.send_to(junk, client).unwrap();
            }
            let challenge = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x41, 1, 2, 3, 4];
            server.send_to(&challenge, client).unwrap();
            let (len2, client2) = server.recv_from(&mut buf).unwrap();
            assert_eq!(len2, base.len() + 4);
            assert_eq!(&buf[base.len()..len2], &[1, 2, 3, 4]);
            let mut reply = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x49, 17];
            reply.extend_from_slice(b"Fixture Server\0rest");
            server.send_to(&reply, client2).unwrap();
        });
        let result = a2s_info_probe("127.0.0.1", port, Duration::from_secs(2)).unwrap();
        assert_eq!(result["scope"], "query");
        assert_eq!(result["reachable"], true);
        assert_eq!(result["serverName"], "Fixture Server");
        handle.join().unwrap();

        // Fixture never answering: bounded timeout and explicit error (no proof of reachability).
        let silent = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        silent
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let silent_port = silent.local_addr().unwrap().port();
        let handle2 = thread::spawn(move || {
            let mut buf = [0u8; 256];
            let _ = silent.recv_from(&mut buf);
        });
        let started = Instant::now();
        assert!(a2s_info_probe("127.0.0.1", silent_port, Duration::from_millis(300)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        handle2.join().unwrap();
        assert!(a2s_info_probe("bad host name", 25565, Duration::from_millis(50)).is_err());
        assert_eq!(
            local_port_report(0, "game", false)["localState"],
            "unconfigured"
        );
        assert_eq!(
            local_port_report(0, "query", true)["localState"],
            "unconfigured"
        );
    }
}
