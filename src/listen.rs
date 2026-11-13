use socket2::SockRef;
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr},
};
use tokio::net::{TcpListener, TcpSocket};

pub(super) async fn bind_listener(address: &str) -> std::io::Result<TcpListener> {
    let Some(port) = address.strip_prefix(':').filter(|port| !port.contains(':')) else {
        return TcpListener::bind(address).await;
    };
    let port = port
        .parse::<u16>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid listen port"))?;
    bind_wildcard(port, dual_stack_listener).await
}

fn dual_stack_listener(port: u16) -> io::Result<TcpListener> {
    // IPV6_V6ONLY defaults vary by OS and sysctl. One dual-stack socket
    // covers both wildcard addresses and selects one shared ephemeral port.
    let socket = TcpSocket::new_v6()?;
    SockRef::from(&socket).set_only_v6(false)?;
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind((Ipv6Addr::UNSPECIFIED, port).into())?;
    socket.listen(1024)
}

async fn bind_wildcard(
    port: u16,
    dual_stack: impl FnOnce(u16) -> io::Result<TcpListener>,
) -> io::Result<TcpListener> {
    match dual_stack(port) {
        Err(e) if ipv6_unavailable(&e) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await,
        result => result,
    }
}

fn ipv6_unavailable(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    use libc::{EADDRNOTAVAIL, EAFNOSUPPORT, ENOPROTOOPT, EOPNOTSUPP, EPROTONOSUPPORT};
    #[cfg(windows)]
    use windows_sys::Win32::Networking::WinSock::{
        WSAEADDRNOTAVAIL as EADDRNOTAVAIL, WSAEAFNOSUPPORT as EAFNOSUPPORT,
        WSAENOPROTOOPT as ENOPROTOOPT, WSAEOPNOTSUPP as EOPNOTSUPP,
        WSAEPROTONOSUPPORT as EPROTONOSUPPORT,
    };
    matches!(
        error.raw_os_error(),
        Some(EAFNOSUPPORT | EPROTONOSUPPORT | ENOPROTOOPT | EADDRNOTAVAIL | EOPNOTSUPP)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn ipv6_unavailable_falls_back_to_ipv4() {
        #[cfg(unix)]
        let unsupported = libc::EAFNOSUPPORT;
        #[cfg(windows)]
        let unsupported = windows_sys::Win32::Networking::WinSock::WSAEAFNOSUPPORT;
        let listener = bind_wildcard(0, |_| Err(io::Error::from_raw_os_error(unsupported)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::UNSPECIFIED);
        let _client = TcpStream::connect((Ipv4Addr::LOCALHOST, addr.port()))
            .await
            .unwrap();
        listener.accept().await.unwrap();
    }

    #[tokio::test]
    async fn shorthand_reaches_both_loopbacks_on_one_port() {
        // IPv4-only systems must still be able to use the shorthand.
        let ipv6 = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_ok();
        let listener = bind_listener(":0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _v4 = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        listener.accept().await.unwrap();
        if ipv6 {
            let _v6 = TcpStream::connect((Ipv6Addr::LOCALHOST, port))
                .await
                .unwrap();
            listener.accept().await.unwrap();
        }
        // A port collision is an error, even if the other family is available.
        assert!(bind_listener(&format!(":{port}")).await.is_err());
    }
}
