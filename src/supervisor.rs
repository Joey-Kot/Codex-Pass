//! HTTP server lifetime and process handoff for scheduled restarts.
use crate::{cli::ProxyOptions, report::Store};
use axum::{
    Extension, Router,
    body::{Body, Bytes, HttpBody},
    extract::{Request, State},
    http::{StatusCode, header::RETRY_AFTER},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use http_body::{Frame, SizeHint};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use std::{
    future::{Future, pending},
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, watch},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};

mod headers;
#[cfg(any(windows, test))]
mod windows;

const IDLE_WINDOW: Duration = Duration::from_secs(60);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);

pub struct Server {
    pub listener: TcpListener,
    pub router: Router,
    pub web: Option<(TcpListener, Router)>,
    pub usage: Option<Store>,
}

pub async fn run<F, Fut>(options: &ProxyOptions, mut setup: F) -> i32
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Server, (i32, String)>>,
{
    let stop = async {
        if let Err(e) = interrupt().await {
            eprintln!("signal error: {e}");
        }
    };
    #[cfg(windows)]
    let stop = {
        use windows::{Mode, prepare};
        let mode = match prepare(options.restart_interval).await {
            Ok(mode) => mode,
            Err(e) => {
                eprintln!("supervisor error: {e}");
                return 1;
            }
        };
        match mode {
            Mode::Parent => {
                return windows::supervise(stop).await.unwrap_or_else(|e| {
                    eprintln!("supervisor error: {e}");
                    1
                });
            }
            Mode::Worker(control) => {
                async move {
                    tokio::select! { _ = stop => {}, _ = windows::parent_gone(control) => {} }
                }
            }
        }
    };
    tokio::pin!(stop);
    loop {
        let prepared = tokio::select! {
            biased;
            _ = &mut stop => return 0,
            prepared = setup() => prepared,
        };
        let Server {
            listener,
            router,
            web,
            usage,
        } = match prepared {
            Ok(server) => server,
            Err((code, message)) => {
                eprintln!("{message}");
                return code;
            }
        };
        let result = serve(
            listener,
            router,
            web,
            options.restart_interval,
            stop.as_mut(),
        )
        .await;
        // Dropped SSE bodies can still have final usage records queued. Drain
        // the writer after the connections and before handing off the process.
        if let Some(usage) = usage {
            let flushed = usage.flush();
            tokio::pin!(flushed);
            // If a stop arrives during a scheduled restart, finish flushing
            // and honor that stop instead of starting another worker.
            let mut stopping = false;
            let result = if matches!(result, Ok(true)) {
                tokio::select! {
                    biased;
                    _ = &mut stop => { stopping = true; flushed.await }
                    flushed = &mut flushed => flushed,
                }
            } else {
                flushed.await
            };
            if let Err(e) = result {
                eprintln!("request usage log error: {e:#}");
            }
            if stopping {
                return 0;
            }
        }
        let restart = match result {
            Ok(restart) => restart,
            Err(e) => {
                eprintln!("server error: {e}");
                return 1;
            }
        };
        if !restart {
            return 0;
        }
        match restart_process() {
            Ok(code) => return code,
            Err(e) => eprintln!(
                "scheduled restart failed: {e}; starting the proxy again in the current process"
            ),
        }
    }
}

#[cfg(unix)]
fn restart_process() -> io::Result<i32> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    Err(std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .exec())
}

#[cfg(windows)]
fn restart_process() -> io::Result<i32> {
    Ok(windows::RESTART)
}

#[cfg(unix)]
async fn interrupt() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
    Ok(())
}

#[cfg(windows)]
async fn interrupt() -> io::Result<()> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};
    let (mut c, mut brk, mut close, mut shutdown) =
        (ctrl_c()?, ctrl_break()?, ctrl_close()?, ctrl_shutdown()?);
    tokio::select! { _ = c.recv() => {}, _ = brk.recv() => {}, _ = close.recv() => {}, _ = shutdown.recv() => {} }
    Ok(())
}

struct Activity {
    state: Mutex<ActivityState>,
    changed: Notify,
}

struct ActivityState {
    active: usize,
    idle_since: Instant,
    restarting: bool,
}

impl Activity {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ActivityState {
                active: 0,
                idle_since: Instant::now(),
                restarting: false,
            }),
            changed: Notify::new(),
        })
    }

    fn begin(self: &Arc<Self>) -> Option<ActiveRequest> {
        let mut state = self.state.lock().unwrap();
        if state.restarting {
            return None;
        }
        state.active += 1;
        if state.active == 1 {
            self.changed.notify_one();
        }
        Some(ActiveRequest(self.clone()))
    }

    async fn wait_for_restart(&self, interval: Duration, idle: Duration) {
        sleep(interval).await;
        eprintln!(
            "scheduled restart is due; waiting for {} seconds without requests",
            idle.as_secs()
        );
        let due = Instant::now();
        loop {
            let deadline = {
                let mut state = self.state.lock().unwrap();
                if state.active == 0 {
                    let at = state.idle_since.max(due) + idle;
                    if at <= Instant::now() {
                        state.restarting = true;
                        return;
                    }
                    Some(at)
                } else {
                    None
                }
            };
            if let Some(at) = deadline {
                tokio::select! { _ = self.changed.notified() => {}, _ = sleep_until(at) => {} }
            } else {
                self.changed.notified().await;
            }
        }
    }
}

pub(crate) struct ActiveRequest(Arc<Activity>);
impl Drop for ActiveRequest {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.active -= 1;
        if state.active == 0 {
            state.idle_since = Instant::now();
            self.0.changed.notify_one();
        }
    }
}

// The handler returns before an SSE body finishes. Keep the activity guard
// with the body through its last frame or a downstream disconnect.
struct ActiveBody {
    inner: Body,
    _guard: Arc<ActiveRequest>,
}

impl HttpBody for ActiveBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

async fn track(
    State(activity): State<Arc<Activity>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(guard) = activity.begin() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(RETRY_AFTER, "1")],
            "server restarting\n",
        )
            .into_response();
    };
    let guard = Arc::new(guard);
    request.extensions_mut().insert(guard.clone());
    next.run(request).await.map(|body| {
        Body::new(ActiveBody {
            inner: body,
            _guard: guard,
        })
    })
}

#[derive(Clone)]
pub(crate) struct ShutdownSignal(pub(crate) watch::Receiver<()>);

// Keeping retry state inside the pending accept future lets graceful shutdown
// and the restart timer interrupt a long backoff without affecting live streams.
trait Accept: Sync {
    fn accept(&self) -> impl Future<Output = io::Result<TcpStream>> + Send;
}

impl Accept for TcpListener {
    async fn accept(&self) -> io::Result<TcpStream> {
        TcpListener::accept(self).await.map(|(socket, _)| socket)
    }
}

fn resource_exhausted(error: &io::Error) -> bool {
    #[cfg(unix)]
    use libc::{EMFILE, ENFILE, ENOBUFS, ENOMEM};
    #[cfg(windows)]
    use windows_sys::Win32::Networking::WinSock::{WSAEMFILE, WSAENOBUFS};
    #[cfg(unix)]
    let retry = matches!(
        error.raw_os_error(),
        Some(EMFILE | ENFILE | ENOBUFS | ENOMEM)
    );
    #[cfg(windows)]
    let retry = matches!(error.raw_os_error(), Some(WSAEMFILE | WSAENOBUFS));
    retry
}

async fn accept_with_retry(listener: &impl Accept) -> io::Result<TcpStream> {
    let mut delay = Duration::from_millis(5);
    loop {
        match listener.accept().await {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            Err(e) if resource_exhausted(&e) => {
                eprintln!("accept error: {e}; retrying in {delay:?}");
                sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
            result => return result,
        }
    }
}

async fn serve(
    listener: impl Accept,
    mut router: Router,
    mut web: Option<(TcpListener, Router)>,
    interval: Duration,
    mut stop: Pin<&mut impl Future<Output = ()>>,
) -> io::Result<bool> {
    let activity = Activity::new();
    if !interval.is_zero() {
        let tracking = middleware::from_fn_with_state(activity.clone(), track);
        router = router.layer(tracking.clone());
        web = web.map(|(listener, router)| (listener, router.layer(tracking)));
        eprintln!(
            "scheduled restart enabled every {} minute(s), followed by a 1m request-free period",
            interval.as_secs() / 60
        );
    }
    let due = async {
        if interval.is_zero() {
            pending::<()>().await;
        }
        activity.wait_for_restart(interval, IDLE_WINDOW).await;
    };
    tokio::pin!(due);
    let mut tasks = JoinSet::new();
    let (shutdown, draining) = watch::channel(());
    router = router.layer(Extension(ShutdownSignal(draining.clone())));
    let mut accepting = Box::pin(accept_with_retry(&listener));
    let accept_web = || async {
        let Some((listener, router)) = &web else {
            return pending().await;
        };
        Ok((accept_with_retry(listener).await?, router.clone()))
    };
    let mut accepting_web = Box::pin(accept_web());
    let mut restarting = loop {
        let (socket, router) = tokio::select! {
            biased;
            _ = &mut stop => break false,
            _ = &mut due => break true,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            connection = async {
                tokio::select! {
                    result = &mut accepting => {
                        accepting.set(accept_with_retry(&listener));
                        result.map(|socket| (socket, router.clone()))
                    }
                    result = &mut accepting_web => {
                        accepting_web.set(accept_web());
                        result
                    }
                }
            } => connection?,
        };
        if let Err(e) = socket.set_nodelay(true) {
            eprintln!("setting TCP_NODELAY: {e}");
        }
        let mut draining = draining.clone();
        tasks.spawn(async move {
            let mut http = hyper::server::conn::http1::Builder::new();
            let timer = headers::HeaderTimer::default();
            http.timer(timer.clone())
                .header_read_timeout(headers::READ_TIMEOUT)
                .max_buf_size(1 << 20);
            let connection = http
                .serve_connection(
                    TokioIo::new(headers::ObservedSocket(socket, timer)),
                    TowerToHyperService::new(router),
                )
                .with_upgrades();
            tokio::pin!(connection);
            tokio::select! {
                result = &mut connection => result,
                _ = draining.changed() => {
                    connection.as_mut().graceful_shutdown();
                    connection.await
                }
            }
        });
    };
    drop(accepting);
    drop(accepting_web);
    drop(listener);
    drop(web);
    drop(shutdown);
    if restarting {
        eprintln!("scheduled restart: no requests remain; shutting down");
        tokio::select! {
            biased;
            _ = &mut stop => restarting = false,
            _ = drain(&mut tasks) => return Ok(true),
        }
    }
    if timeout(SHUTDOWN_GRACE, drain(&mut tasks)).await.is_err() {
        tasks.shutdown().await;
    }
    Ok(restarting)
}

async fn drain<T: 'static>(tasks: &mut JoinSet<T>) {
    while tasks.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use futures_util::stream;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[cfg(unix)]
    const FULL: i32 = libc::EMFILE;
    #[cfg(windows)]
    const FULL: i32 = windows_sys::Win32::Networking::WinSock::WSAEMFILE;

    struct OneConnection {
        socket: Mutex<Option<TcpStream>>,
        retries: tokio::sync::mpsc::UnboundedSender<Instant>,
    }

    impl Accept for OneConnection {
        async fn accept(&self) -> io::Result<TcpStream> {
            if let Some(stream) = self.socket.lock().unwrap().take() {
                return Ok(stream);
            }
            self.retries.send(Instant::now()).unwrap();
            Err(io::Error::from_raw_os_error(FULL))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn descriptor_exhaustion_backs_off_with_a_bound() {
        let (retries, mut attempts) = tokio::sync::mpsc::unbounded_channel();
        let listener = OneConnection {
            socket: Mutex::new(None),
            retries,
        };
        let task = tokio::spawn(async move { accept_with_retry(&listener).await });
        let mut last = attempts.recv().await.unwrap();
        for ms in [5, 10, 20, 40, 80, 160, 320, 640, 1000, 1000] {
            let next = attempts.recv().await.unwrap();
            assert_eq!(next - last, Duration::from_millis(ms));
            last = next;
        }
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_during_backoff_drains_existing_stream() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            sync::{mpsc, oneshot},
        };
        let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut client = TcpStream::connect(socket.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, _) = socket.accept().await.unwrap();
        let (retries, mut attempts) = mpsc::unbounded_channel();
        let listener = OneConnection {
            socket: Mutex::new(Some(accepted)),
            retries,
        };
        let (stop, signal) = oneshot::channel();
        let (release, hold) = oneshot::channel::<()>();
        let hold = Arc::new(Mutex::new(Some(hold)));
        let app = Router::new().route(
            "/",
            get(move || {
                let hold = hold.lock().unwrap().take().unwrap();
                async move {
                    Body::from_stream(async_stream::stream! {
                        yield Ok::<_,io::Error>("data: start\n\n");
                        let _ = hold.await;
                        yield Ok("data: end\n\n");
                    })
                }
            }),
        );
        let serving = tokio::spawn(async move {
            let wait = async {
                let _ = signal.await;
            };
            tokio::pin!(wait);
            serve(listener, app, None, Duration::ZERO, wait.as_mut()).await
        });
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut lines = BufReader::new(client).lines();
        while lines.next_line().await.unwrap().unwrap() != "data: start" {}

        // Leave a 1 s retry timer outstanding, then request shutdown and let
        // the connected client finish. The server must never wait for that timer.
        for _ in 0..10 {
            attempts.recv().await.unwrap();
        }
        stop.send(()).unwrap();
        tokio::task::yield_now().await;
        assert!(!serving.is_finished());
        release.send(()).unwrap();
        while lines.next_line().await.unwrap().unwrap() != "data: end" {}
        assert!(
            !timeout(Duration::from_millis(250), serving)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn restart_waits_for_stream_and_a_full_idle_window() {
        let activity = Activity::new();
        let router = Router::new()
            .route(
                "/",
                get(|| async { Body::from_stream(stream::pending::<Result<Bytes, io::Error>>()) }),
            )
            .layer(middleware::from_fn_with_state(activity.clone(), track));
        let mut response = router
            .clone()
            .oneshot(Request::new(Body::empty()))
            .await
            .unwrap();
        let due = activity.wait_for_restart(Duration::from_secs(60), Duration::from_secs(60));
        tokio::pin!(due);
        assert!(timeout(Duration::from_secs(180), &mut due).await.is_err());
        assert!(
            timeout(Duration::from_secs(30), response.body_mut().frame())
                .await
                .is_err()
        );
        drop(response);
        assert!(timeout(Duration::from_secs(59), &mut due).await.is_err());
        let next = activity.begin().unwrap();
        drop(next);
        assert!(timeout(Duration::from_secs(59), &mut due).await.is_err());
        due.await;
        let response = router.oneshot(Request::new(Body::empty())).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "1");
    }

    #[tokio::test]
    async fn http_listener_keeps_an_upgraded_socket_active_until_close() {
        use axum::extract::ws::{Message, WebSocketUpgrade};
        use futures_util::StreamExt;
        use tokio::sync::oneshot;
        use tokio_tungstenite::connect_async;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/ws", get(|ws: WebSocketUpgrade, Extension(guard): Extension<Arc<ActiveRequest>>| async move {
                ws.on_upgrade(move |mut socket| async move {
                    let _active = guard;
                    socket.send(Message::Text("ready".into())).await.unwrap();
                    let _ = socket.recv().await;
                })
            }))
            .route("/active", get(|Extension(guard): Extension<Arc<ActiveRequest>>| async move {
                guard.0.state.lock().unwrap().active.to_string()
            }));
        let (stop, signal) = oneshot::channel();
        let serving = tokio::spawn(async move {
            let wait = async {
                let _ = signal.await;
            };
            tokio::pin!(wait);
            serve(
                listener,
                app,
                None,
                Duration::from_secs(3600),
                wait.as_mut(),
            )
            .await
        });
        let (mut socket, _) = connect_async(format!("ws://{address}/ws")).await.unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap().into_text().unwrap(),
            "ready"
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{address}/active");
        assert_eq!(
            client.get(&url).send().await.unwrap().text().await.unwrap(),
            "2"
        );
        socket.close(None).await.unwrap();
        timeout(Duration::from_secs(2), async {
            loop {
                if client.get(&url).send().await.unwrap().text().await.unwrap() == "1" {
                    break;
                }
            }
        })
        .await
        .unwrap();
        stop.send(()).unwrap();
        assert!(!serving.await.unwrap().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn idle_window_starts_after_interval() {
        let activity = Activity::new();
        let start = Instant::now();
        activity
            .wait_for_restart(Duration::from_secs(30), Duration::from_secs(60))
            .await;
        assert!(start.elapsed() >= Duration::from_secs(90));
    }
}
