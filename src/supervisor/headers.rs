//! Hyper uses the same timeout while waiting for a keep-alive request and
//! reading its headers. Give idle clients 60 seconds, then give them 10
//! seconds to supply the headers once the next request starts arriving.
use hyper::rt::{Sleep, Timer};
use hyper_util::rt::TokioTimer;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::Notify,
};

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(10);
const KEEP_ALIVE: Duration = Duration::from_secs(60);

#[derive(Default, Clone)]
pub(super) struct HeaderTimer(Arc<Mutex<TimerState>>);
#[derive(Default)]
struct TimerState {
    seen_headers: bool,
    first_read: Weak<Notify>,
}

impl Timer for HeaderTimer {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        self.sleep_until(self.now() + duration)
    }
    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        let mut state = self.0.lock().unwrap();
        if !state.seen_headers {
            state.seen_headers = true;
            return TokioTimer::new().sleep_until(deadline);
        }
        let first_read = Arc::new(Notify::new());
        state.first_read = Arc::downgrade(&first_read);
        let idle_deadline = deadline - READ_TIMEOUT + KEEP_ALIVE;
        Box::pin(IdleSleep(Box::pin(async move {
            tokio::select! {
                _ = tokio::time::sleep_until(idle_deadline.into()) => {},
                _ = first_read.notified() => tokio::time::sleep(READ_TIMEOUT).await,
            }
        })))
    }

    fn now(&self) -> Instant {
        tokio::time::Instant::now().into_std()
    }
}

struct IdleSleep(Pin<Box<dyn Future<Output = ()> + Send + Sync>>);
impl Sleep for IdleSleep {}
impl Future for IdleSleep {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.0.as_mut().poll(cx)
    }
}

pub(super) struct ObservedSocket(pub TcpStream, pub HeaderTimer);

impl AsyncRead for ObservedSocket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let old_len = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if buf.filled().len() > old_len
            && let Some(first_read) =
                std::mem::take(&mut self.1.0.lock().unwrap().first_read).upgrade()
        {
            first_read.notify_one();
        }
        result
    }
}

impl AsyncWrite for ObservedSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn idle_and_header_deadlines_are_independent() {
        let timer = HeaderTimer::default();
        let start = tokio::time::Instant::now();
        timer.sleep(READ_TIMEOUT).await;
        assert_eq!(start.elapsed(), READ_TIMEOUT);
        timer.sleep(READ_TIMEOUT).await;
        assert_eq!(start.elapsed(), READ_TIMEOUT + KEEP_ALIVE);
        let mut deadline = timer.sleep(READ_TIMEOUT);
        let start = tokio::time::Instant::now();
        assert!(
            tokio::time::timeout(Duration::from_secs(52), &mut deadline)
                .await
                .is_err()
        );
        let signal = timer.0.lock().unwrap().first_read.upgrade().unwrap();
        signal.notify_one();
        deadline.await;
        assert_eq!(start.elapsed(), Duration::from_secs(62));
    }
}
