//! Windows keeps the original process under its caller's control. Workers use
//! a local authenticated connection to notice supervisor exit and drain safely.
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

#[cfg(windows)]
use std::{env, future::Future, process::ExitStatus};
#[cfg(windows)]
use tokio::{process::Command, time::sleep};

#[cfg(windows)]
const CONTROL_ENV: &str = "CODEXPASS_INTERNAL_SUPERVISOR";
#[cfg(windows)]
pub(super) const RESTART: i32 = 75;
const HANDSHAKE: Duration = Duration::from_secs(15);
#[cfg(windows)]
const STOP_WAIT: Duration = Duration::from_secs(20);

#[cfg(windows)]
pub(super) enum Mode {
    Parent,
    Worker(Option<TcpStream>),
}

#[cfg(windows)]
pub(super) async fn prepare(interval: Duration) -> io::Result<Mode> {
    if let Ok(control) = env::var(CONTROL_ENV)
        && !control.is_empty()
    {
        return connect(&control).await.map(|s| Mode::Worker(Some(s)));
    }
    Ok(if interval.is_zero() {
        Mode::Worker(None)
    } else {
        Mode::Parent
    })
}

fn parse_control(control: &str) -> io::Result<(SocketAddr, &str)> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid supervisor connection details",
        )
    };
    let (address, secret) = control.split_once('|').ok_or_else(invalid)?;
    let address = address.parse::<SocketAddr>().map_err(|_| invalid())?;
    if address.ip() != Ipv4Addr::LOCALHOST
        || secret.len() != 64
        || !secret.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    Ok((address, secret))
}

async fn connect(control: &str) -> io::Result<TcpStream> {
    let (addr, secret) = parse_control(control)?;
    timeout(HANDSHAKE, async {
        let mut socket = TcpStream::connect(addr).await?;
        socket.write_all(secret.as_bytes()).await?;
        if socket.read_u8().await? != 1 {
            return Err(io::Error::other(
                "supervisor did not acknowledge the worker",
            ));
        }
        Ok(socket)
    })
    .await?
}

pub(super) async fn parent_gone(control: Option<TcpStream>) {
    let Some(mut socket) = control else {
        return std::future::pending().await;
    };
    let _ = tokio::io::copy(&mut socket, &mut tokio::io::sink()).await;
}

async fn accept(listener: &TcpListener, secret: &str) -> io::Result<TcpStream> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut provided = [0u8; 64];
        if stream.read_exact(&mut provided).await.is_ok()
            && bool::from(secret.as_bytes().ct_eq(&provided))
            && stream.write_u8(1).await.is_ok()
        {
            return Ok(stream);
        }
    }
}

#[cfg(windows)]
fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

#[cfg(windows)]
pub(super) async fn supervise(stop: impl Future<Output = ()>) -> io::Result<i32> {
    tokio::pin!(stop);
    let exe = env::current_exe()?;
    loop {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let secret = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let control = format!("{}|{secret}", listener.local_addr()?);
        let mut worker = Command::new(&exe)
            .args(env::args_os().skip(1))
            .env(CONTROL_ENV, control)
            .kill_on_drop(true)
            .spawn()?;
        let connection = tokio::select! {
            biased;
            _ = &mut stop => {
                let _ = worker.kill().await;
                return Ok(0);
            }
            status = worker.wait() => {
                let code = exit_code(status?);
                if code == RESTART { continue; }
                return Ok(code);
            }
            connection = accept(&listener, &secret) => connection?,
            _ = sleep(HANDSHAKE) => {
                let _ = worker.kill().await;
                return Err(io::Error::new(io::ErrorKind::TimedOut,"worker did not connect"));
            }
        };
        drop(listener);
        tokio::select! {
            biased;
            _ = &mut stop => {
                drop(connection);
                if timeout(STOP_WAIT, worker.wait()).await.is_err() {let _ = worker.kill().await;}
                return Ok(0);
            }
            status = worker.wait() => {
                let code = exit_code(status?);
                if code != RESTART { return Ok(code); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_control_only() {
        let secret = "a".repeat(64);
        assert!(parse_control(&format!("127.0.0.1:1234|{secret}")).is_ok());
        for bad in [
            format!("192.168.1.1:1234|{secret}"),
            "127.0.0.1:80|short".into(),
        ] {
            assert!(parse_control(&bad).is_err());
        }
    }

    #[tokio::test]
    async fn worker_observes_parent_disconnect() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let secret = "a".repeat(64);
        let control = format!("{}|{secret}", listener.local_addr().unwrap());
        let (server, worker) = tokio::join!(accept(&listener, &secret), connect(&control));
        let server = server.unwrap();
        let closed = parent_gone(Some(worker.unwrap()));
        tokio::pin!(closed);
        assert!(
            timeout(Duration::from_millis(10), &mut closed)
                .await
                .is_err()
        );
        drop(server);
        timeout(Duration::from_secs(1), closed).await.unwrap();
    }
}
