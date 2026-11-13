//! Keep timeouts local to one HTTP exchange, including on a shared HTTP/2
//! connection. Upload progress resets the header wait. For responses the read
//! deadline runs only while the caller is waiting for the next chunk.
use anyhow::{Context, Result, bail};
use axum::http::{HeaderMap, Method, StatusCode, header};
use bytes::Bytes;
use futures_util::Stream;
use reqwest::{Client, Url};
use std::{future::pending, io, pin::Pin, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};

type BodyStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

pub(super) struct Upstream {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: BodyStream,
}

#[derive(Clone, Copy)]
struct Progress {
    at: Instant,
    writing: bool,
}

fn timed_out(what: &str, after: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("upstream {what} timeout after {after:?}"),
    )
}

// After an early HTTP/2 response only the upload watch remains active. Mark
// the end even if hyper stops polling the body once Content-Length is reached.
struct Upload(watch::Sender<Progress>);
impl Upload {
    fn mark(&self, writing: bool) {
        self.0.send_replace(Progress {
            at: Instant::now(),
            writing,
        });
    }
}
impl Drop for Upload {
    fn drop(&mut self) {
        self.mark(false);
    }
}

async fn idle(
    progress: &mut watch::Receiver<Progress>,
    timeout: Duration,
    headers: bool,
) -> io::Error {
    if timeout.is_zero() {
        return pending().await;
    }
    loop {
        let last = *progress.borrow_and_update();
        if !headers && !last.writing {
            return pending().await;
        }
        let deadline = last.at + timeout;
        tokio::select! {
            biased;
            changed = progress.changed() => {
                if changed.is_err() {
                    if !headers { return pending().await; }
                    sleep_until(deadline).await;
                    return timed_out("response header", timeout);
                }
            }
            _ = sleep_until(deadline) => {
                return timed_out(if last.writing { "request write idle" } else { "response header" }, timeout);
            },
        }
    }
}

pub(super) async fn send(
    client: &Client,
    mut method: Method,
    target: &str,
    mut headers: HeaderMap,
    mut body: Bytes,
    timeout: Duration,
) -> Result<Upstream> {
    let mut url = Url::parse(target).context("invalid upstream URL")?;
    for hop in 0..=10 {
        let (progress, mut watch) = watch::channel(Progress {
            at: Instant::now(),
            writing: !body.is_empty(),
        });
        let mut builder = client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        if !body.is_empty() {
            let mut bytes = body.clone();
            builder = builder.header(header::CONTENT_LENGTH, bytes.len());
            if timeout.is_zero() {
                builder = builder.body(bytes);
                drop(progress);
            } else {
                let upload = Upload(progress);
                let frames = async_stream::stream! {
                    while !bytes.is_empty() {
                        let frame = bytes.split_to(bytes.len().min(16 * 1024));
                        upload.mark(true);
                        yield Ok::<_, io::Error>(frame);
                    }
                    drop(upload);
                };
                builder = builder.body(reqwest::Body::wrap_stream(frames));
            }
        } else {
            drop(progress);
        }
        let response = tokio::select! {
            biased;
            result = builder.send() => result.context("send upstream request")?,
            e = idle(&mut watch, timeout, true) => return Err(e.into()),
        };
        let status = response.status();
        let dest = match status {
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => response.headers().get(header::LOCATION),
            _ => None,
        };
        if let Some(dest) = dest {
            if hop == 10 {
                bail!("too many upstream redirects");
            }
            let next = url
                .join(dest.to_str()?)
                .context("invalid upstream redirect")?;
            if next.origin() != url.origin() {
                for key in [
                    "authorization",
                    "cookie",
                    "proxy-authorization",
                    "chatgpt-account-id",
                ] {
                    headers.remove(key);
                }
            }
            if matches!(status.as_u16(), 301..=303)
                && method != Method::GET
                && method != Method::HEAD
            {
                method = Method::GET;
                body = Bytes::new();
                for key in [
                    header::CONTENT_TYPE,
                    header::CONTENT_ENCODING,
                    header::CONTENT_LENGTH,
                ] {
                    headers.remove(key);
                }
            }
            url = next;
            continue;
        }
        let headers = response.headers().clone();
        let body = response_body(response, watch, timeout);
        return Ok(Upstream {
            status,
            headers,
            body,
        });
    }
    unreachable!()
}

async fn read_chunk(
    response: &mut reqwest::Response,
    timeout: Duration,
) -> io::Result<Option<Bytes>> {
    let read = response.chunk();
    let result = if timeout.is_zero() {
        read.await
    } else {
        tokio::time::timeout(timeout, read)
            .await
            .map_err(|_| timed_out("response read idle", timeout))?
    };
    result.map_err(io::Error::other)
}

fn response_body(
    mut response: reqwest::Response,
    mut watch: watch::Receiver<Progress>,
    timeout: Duration,
) -> BodyStream {
    if timeout.is_zero() || !watch.borrow().writing {
        return Box::pin(async_stream::try_stream! {
            while let Some(bytes) = read_chunk(&mut response, timeout).await? { yield bytes; }
        });
    }

    // An HTTP/2 peer can start its response before it consumes our upload.
    // Keep its write deadline alive independently of downstream polling. The
    // worker only reads response data on demand, preserving backpressure.
    let (demand, mut requests) = mpsc::channel::<oneshot::Sender<Option<Bytes>>>(1);
    let worker = tokio::spawn(async move {
        let serve = async {
            while let Some(mut reply) = requests.recv().await {
                tokio::select! {
                    _ = reply.closed() => break,
                    result = read_chunk(&mut response, timeout) => {
                        let bytes = result?;
                        let end = bytes.is_none();
                        if reply.send(bytes).is_err() || end { break; }
                    }
                }
            }
            Ok::<_, io::Error>(())
        };
        tokio::select! {
            biased;
            err = idle(&mut watch, timeout, false) => Err(err),
            result = serve => result,
        }
    });
    Box::pin(async_stream::try_stream! {
        loop {
            let (tx, rx) = oneshot::channel();
            if demand.send(tx).await.is_err() { break; }
            match rx.await {
                Ok(Some(bytes)) => yield bytes,
                _ => break,
            }
        }
        worker.await.map_err(io::Error::other)??;
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        extract::Request,
        response::Redirect,
        routing::{any, get},
    };
    use futures_util::StreamExt;
    use std::sync::Arc;
    use tokio::{net::TcpListener, task::JoinHandle};

    struct Mock {
        address: String,
        task: JoinHandle<()>,
    }
    impl Drop for Mock {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    async fn serve(router: Router) -> Mock {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", tcp.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(tcp, router).await.unwrap();
        });
        Mock { address, task }
    }

    fn client(h2: bool) -> Client {
        let b = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        (if h2 { b.http2_prior_knowledge() } else { b })
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn redirects_replay_upload_without_forwarding_credentials_to_another_origin() {
        let destination = serve(Router::new().route(
            "/end",
            any(|req: Request| async {
                assert_eq!(req.method(), Method::POST);
                assert!(req.headers().get("authorization").is_none());
                assert!(req.headers().get("chatgpt-account-id").is_none());
                req.into_body()
            }),
        ))
        .await;
        let loc = format!("{}/end", destination.address);
        let original = serve(Router::new().route(
            "/start",
            any(move || async move { Redirect::temporary(&loc) }),
        ))
        .await;
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer dummy".parse().unwrap());
        headers.insert("chatgpt-account-id", "dummy".parse().unwrap());
        let mut r = send(
            &client(false),
            Method::POST,
            &format!("{}/start", original.address),
            headers,
            Bytes::from_static(b"request-data"),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.body.next().await.unwrap().unwrap(), "request-data");
    }

    #[tokio::test]
    async fn read_deadline_starts_when_polled_and_ignores_downstream_processing() {
        let trigger = Arc::new(tokio::sync::Notify::new());
        let ready = trigger.clone();
        let server = serve(Router::new().route(
            "/",
            get(move || {
                let ready = ready.clone();
                async {
                    Body::from_stream(async_stream::stream! {
                        yield Ok::<_, io::Error>(Bytes::from_static(b"a"));
                        ready.notified().await;
                        yield Ok(Bytes::from_static(b"b"));
                        pending::<()>().await;
                    })
                }
            }),
        ))
        .await;
        let timeout = Duration::from_millis(200);
        let mut r = send(
            &client(false),
            Method::GET,
            &server.address,
            HeaderMap::new(),
            Bytes::new(),
            timeout,
        )
        .await
        .unwrap();
        assert_eq!(r.body.next().await.unwrap().unwrap(), "a");
        tokio::time::sleep(timeout * 2).await;
        trigger.notify_one();
        assert_eq!(r.body.next().await.unwrap().unwrap(), "b");
        assert_eq!(
            r.body.next().await.unwrap().unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[tokio::test]
    async fn early_h2_headers_do_not_disable_a_stalled_upload_deadline() {
        let server = serve(
            Router::new()
                .route(
                    "/blocked",
                    any(|req: Request| async {
                        Body::from_stream(async_stream::stream! {
                            // Keep the upload unread and the response active.
                            let _unread = req.into_body();
                            loop {
                                yield Ok::<_, io::Error>(Bytes::from_static(b": ready\n\n"));
                                tokio::time::sleep(Duration::from_millis(12)).await;
                            }
                        })
                    }),
                )
                .route("/health", get(|| async { "OK" })),
        )
        .await;
        let http = client(true);
        let timeout = Duration::from_millis(300);
        let mut blocked = send(
            &http,
            Method::POST,
            &format!("{}/blocked", server.address),
            HeaderMap::new(),
            Bytes::from(vec![1u8; 8 << 20]),
            timeout,
        )
        .await
        .unwrap();
        assert!(blocked.body.next().await.unwrap().is_ok());
        let other = send(
            &http,
            Method::GET,
            &format!("{}/health", server.address),
            HeaderMap::new(),
            Bytes::new(),
            timeout,
        )
        .await
        .unwrap();
        assert_eq!(other.status, StatusCode::OK);
        let err = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Err(e) = blocked.body.next().await.expect("blocked stream ended") {
                    break e;
                }
            }
        })
        .await
        .expect("upload watch failed to fire");
        assert!(err.to_string().contains("write idle"), "{err}");
        let mut healthy = send(
            &http,
            Method::GET,
            &format!("{}/health", server.address),
            HeaderMap::new(),
            Bytes::new(),
            timeout,
        )
        .await
        .unwrap();
        assert_eq!(healthy.body.next().await.unwrap().unwrap(), "OK");
    }
    #[derive(Clone, Copy, Debug)]
    enum Interrupt {
        Deadline,
        UnpolledDeadline,
        Drop,
    }

    // Accept exactly one TCP connection. The companion stream must survive the
    // cancellation on that same connection, even if the client would normally retry.
    async fn assert_upstream_releases_upload(interrupt: Interrupt) {
        use hyper::{
            Request as HyperRequest, Response as HyperResponse, body::Incoming, service::service_fn,
        };
        use hyper_util::rt::{TokioExecutor, TokioIo};
        use tokio::sync::Notify;

        struct Release(Arc<Notify>);
        impl Drop for Release {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }

        let released = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let release_server = released.clone();
        let resume_server = resume.clone();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            drop(listener);
            let handler = service_fn(move |request: HyperRequest<Incoming>| {
                let released = release_server.clone();
                let resume = resume_server.clone();
                async move {
                    let body = if request.uri().path() == "/blocked" {
                        let upload = request.into_body();
                        let release = Release(released);
                        Body::from_stream(async_stream::stream! {
                            let _upload = upload;
                            let _release = release;
                            // No upload reads/windows updates, but headers and
                            // the first DATA frame have reached the client.
                            yield Ok::<_, io::Error>(Bytes::from_static(b"ready"));
                            pending::<()>().await;
                        })
                    } else {
                        Body::from_stream(async_stream::stream! {
                            yield Ok::<_, io::Error>(Bytes::from_static(b"other started"));
                            resume.notified().await;
                            yield Ok(Bytes::from_static(b"other finished"));
                        })
                    };
                    Ok::<_, std::convert::Infallible>(HyperResponse::new(body))
                }
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .initial_stream_window_size(16 * 1024)
                .serve_connection(TokioIo::new(socket), handler)
                .await;
        });
        let _server = Mock {
            address: address.clone(),
            task: server,
        };
        let http = client(true);
        let timeout = match interrupt {
            Interrupt::Deadline | Interrupt::UnpolledDeadline => Duration::from_millis(300),
            Interrupt::Drop => Duration::from_secs(5),
        };
        let mut blocked = send(
            &http,
            Method::POST,
            &format!("{address}/blocked"),
            HeaderMap::new(),
            Bytes::from(vec![1; 8 << 20]),
            timeout,
        )
        .await
        .unwrap();
        if !matches!(interrupt, Interrupt::UnpolledDeadline) {
            assert_eq!(blocked.body.next().await.unwrap().unwrap(), "ready");
        }
        let mut other = send(
            &http,
            Method::GET,
            &format!("{address}/other"),
            HeaderMap::new(),
            Bytes::new(),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(other.body.next().await.unwrap().unwrap(), "other started");
        if matches!(interrupt, Interrupt::Deadline) {
            assert_eq!(
                blocked.body.next().await.unwrap().unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }
        // Hold the entire downstream response in the unpolled variant; only
        // the independently running watchdog can cancel this upload.
        let mut held = Some(blocked);
        if !matches!(interrupt, Interrupt::UnpolledDeadline) {
            drop(held.take());
        }
        tokio::time::timeout(Duration::from_secs(2), released.notified())
            .await
            .unwrap_or_else(|_| {
                panic!("upstream did not release flow-controlled upload after {interrupt:?}")
            });
        if let Some(mut unpolled) = held {
            assert_eq!(
                unpolled.body.next().await.unwrap().unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }
        resume.notify_one();
        let mut remainder = Vec::new();
        while let Some(chunk) = other.body.next().await {
            remainder.extend_from_slice(&chunk.expect("companion stream was reset"));
        }
        assert_eq!(remainder, b"other finished");
    }

    #[tokio::test]
    async fn early_h2_drop_releases_upload_on_upstream() {
        assert_upstream_releases_upload(Interrupt::Drop).await;
    }

    #[tokio::test]
    async fn early_h2_deadline_releases_upload_on_upstream() {
        assert_upstream_releases_upload(Interrupt::Deadline).await;
    }
    #[tokio::test]
    async fn early_h2_stalled_upload_times_out_even_without_any_body_polls() {
        assert_upstream_releases_upload(Interrupt::UnpolledDeadline).await;
    }
}
