use std::ffi::{c_int, c_void};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_ACK: u8 = 5;

const SOL_SOCKET: c_int = 1;
const SO_REUSEADDR: c_int = 2;
const SO_BROADCAST: c_int = 6;
const SO_BINDTODEVICE: c_int = 25;

extern "C" {
    fn setsockopt(
        sockfd: c_int,
        level: c_int,
        optname: c_int,
        optval: *const c_void,
        optlen: u32,
    ) -> c_int;
}

/// Construye una respuesta DHCP OFFER o ACK (RFC 2131) para un paquete entrante.
/// Devuelve `(paquete, es_ack)` o `None` si el paquete no es DISCOVER ni REQUEST válido.
pub fn build_dhcp_reply(
    req: &[u8],
    server_ip: Ipv4Addr,
    client_ip: Ipv4Addr,
) -> Option<(Vec<u8>, bool)> {
    if req.len() < 240 || req[0] != 1 || req[236..240] != MAGIC_COOKIE {
        return None;
    }

    // Buscar opción 53 (DHCP Message Type)
    let mut msg_type = None;
    let mut i = 240;
    while i < req.len() {
        let opt = req[i];
        if opt == 255 {
            break;
        }
        if opt == 0 {
            i += 1;
            continue;
        }
        if i + 1 >= req.len() {
            break;
        }
        let len = req[i + 1] as usize;
        if i + 2 + len > req.len() {
            break;
        }
        if opt == 53 && len >= 1 {
            msg_type = Some(req[i + 2]);
        }
        i += 2 + len;
    }

    let reply_type = match msg_type? {
        DHCP_DISCOVER => DHCP_OFFER,
        DHCP_REQUEST => DHCP_ACK,
        _ => return None,
    };

    let mut pkt = vec![0u8; 300];
    pkt[0] = 2; // BOOTREPLY
    pkt[1] = req[1]; // htype (1 = Ethernet)
    pkt[2] = req[2]; // hlen (6)
    pkt[4..8].copy_from_slice(&req[4..8]); // xid
    pkt[10..12].copy_from_slice(&req[10..12]); // flags
    pkt[16..20].copy_from_slice(&client_ip.octets()); // yiaddr
    pkt[20..24].copy_from_slice(&server_ip.octets()); // siaddr
    pkt[28..44].copy_from_slice(&req[28..44]); // chaddr
    pkt[236..240].copy_from_slice(&MAGIC_COOKIE);

    let mut o = 240;
    let mut push_opt = |code: u8, data: &[u8]| {
        pkt[o] = code;
        pkt[o + 1] = data.len() as u8;
        pkt[o + 2..o + 2 + data.len()].copy_from_slice(data);
        o += 2 + data.len();
    };
    push_opt(53, &[reply_type]); // DHCP Message Type
    push_opt(54, &server_ip.octets()); // Server Identifier
    push_opt(51, &86400u32.to_be_bytes()); // Lease Time (24 h)
    push_opt(1, &[255, 255, 255, 0]); // Subnet Mask
    push_opt(3, &server_ip.octets()); // Router
    pkt[o] = 255; // End
    o += 1;
    pkt.truncate(o.max(300));

    Some((pkt, reply_type == DHCP_ACK))
}

/// Arranca el servidor DHCP en UDP 67 enlazado a `iface` (p.ej. `wlp1s0`).
/// Marca `client_ready` a `true` cuando el GamePad completa el ACK.
pub fn run_dhcp_server(
    iface: &str,
    server_ip: Ipv4Addr,
    client_ip: Ipv4Addr,
    running: Arc<AtomicBool>,
    client_ready: Arc<AtomicBool>,
) -> Result<(), String> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 67))
        .map_err(|e| format!("bind UDP:67 falló: {e}"))?;
    let fd = sock.as_raw_fd();
    let one: c_int = 1;
    unsafe {
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_REUSEADDR,
            (&one as *const c_int) as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_BROADCAST,
            (&one as *const c_int) as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
        if !iface.is_empty() {
            let mut ifname = iface.as_bytes().to_vec();
            ifname.push(0);
            let _ = setsockopt(
                fd,
                SOL_SOCKET,
                SO_BINDTODEVICE,
                ifname.as_ptr() as *const c_void,
                ifname.len() as u32,
            );
        }
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
    let bcast = SocketAddrV4::new(Ipv4Addr::BROADCAST, 68);
    let mut buf = [0u8; 1024];

    eprintln!("[drcd/dhcp] Escuchando UDP:67 en {iface} ({server_ip} -> {client_ip})");
    while running.load(Ordering::Relaxed) {
        match sock.recv_from(&mut buf) {
            Ok((n, _src)) => {
                if let Some((reply, is_ack)) = build_dhcp_reply(&buf[..n], server_ip, client_ip) {
                    let _ = sock.send_to(&reply, bcast);
                    if is_ack {
                        eprintln!("[drcd/dhcp] ACK enviado: GamePad listo en {client_ip}");
                        client_ready.store(true, Ordering::SeqCst);
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_req(msg_type: u8) -> Vec<u8> {
        let mut p = vec![0u8; 260];
        p[0] = 1; // BOOTREQUEST
        p[1] = 1; // Ethernet
        p[2] = 6;
        p[4..8].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]); // xid
        p[28..34].copy_from_slice(&[0xcc, 0xfb, 0x65, 0xbf, 0x44, 0x29]); // GamePad MAC
        p[236..240].copy_from_slice(&MAGIC_COOKIE);
        p[240] = 53;
        p[241] = 1;
        p[242] = msg_type;
        p[243] = 255;
        p
    }

    #[test]
    fn dhcp_discover_and_request_replies() {
        let srv = Ipv4Addr::new(192, 168, 1, 10);
        let cli = Ipv4Addr::new(192, 168, 1, 11);

        let (offer, is_ack) = build_dhcp_reply(&make_req(DHCP_DISCOVER), srv, cli).unwrap();
        assert!(!is_ack);
        assert_eq!(offer[0], 2);
        assert_eq!(&offer[4..8], &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&offer[16..20], &[192, 168, 1, 11]);
        assert_eq!(&offer[20..24], &[192, 168, 1, 10]);
        assert_eq!(offer[240..243], [53, 1, DHCP_OFFER]);

        let (ack, is_ack2) = build_dhcp_reply(&make_req(DHCP_REQUEST), srv, cli).unwrap();
        assert!(is_ack2);
        assert_eq!(ack[240..243], [53, 1, DHCP_ACK]);
    }
}
