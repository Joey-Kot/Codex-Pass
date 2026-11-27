mod listen;
use codex_pass::{
    account,
    auth::Pool,
    cli::{self, Command, ProxyOptions},
    debug::Logger,
    proxy::{self, Config},
    report::{self, Store, web},
    supervisor,
};
use listen::bind_listener;
use reqwest::{Client, redirect::Policy};
use std::{process::ExitCode, time::Duration};

#[tokio::main]
async fn main() -> ExitCode {
    let code = match cli::parse(std::env::args_os().skip(1).collect()) {
        Err(e) => {
            eprint!("{}", e.text);
            e.code
        }
        Ok(Command::Account(o)) => {
            account::run(
                &o.command,
                &o.auth_files,
                o.reset_number.unwrap_or(0),
                &o.client_version,
            )
            .await
        }
        Ok(Command::Report(o)) => report::run(&o),
        Ok(Command::Proxy(o)) => supervisor::run(&o, || setup(&o)).await,
    };
    ExitCode::from(code as u8)
}

fn setup_error(error: impl std::fmt::Display) -> (i32, String) {
    (2, format!("error: {error}"))
}

async fn setup(o: &ProxyOptions) -> Result<supervisor::Server, (i32, String)> {
    // The data path follows redirects itself so it can replay streamed uploads
    // and remove credentials on changes of origin.
    let client = Client::builder()
        .redirect(Policy::none())
        .pool_max_idle_per_host(256)
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(setup_error)?;
    // OAuth payloads are small fixed-size JSON, with no long response stream.
    let mut oauth = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(30));
    if !o.upstream_timeout.is_zero() {
        oauth = oauth.timeout(o.upstream_timeout);
    }
    let pool =
        Pool::load(&o.auth_files, oauth.build().map_err(setup_error)?).map_err(setup_error)?;
    let count = pool.len();
    let debug = o
        .debug_path
        .as_deref()
        .map(Logger::open)
        .transpose()
        .map_err(setup_error)?;
    let store = o
        .log_directory
        .as_deref()
        .map(Store::open)
        .transpose()
        .map_err(setup_error)?;
    let router = proxy::router(Config {
        keys: o.api_keys.clone(),
        codex: o.codex,
        pool: pool.clone(),
        client: client.clone(),
        max_body: o.max_body_bytes,
        timeout: o.upstream_timeout,
        debug,
        store: store.clone(),
        upstream: proxy::UPSTREAM.to_owned(),
    })
    .map_err(setup_error)?;
    let listener = bind_listener(&o.listen)
        .await
        .map_err(|e| (1, format!("server error: {e}")))?;
    let addr = listener
        .local_addr()
        .map_err(|e| (1, format!("server error: {e}")))?;
    let web = if let Some(address) = &o.web_listen {
        let listener = bind_listener(address)
            .await
            .map_err(|e| (1, format!("web listen error at {address}: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| (1, format!("web listen error at {address}: {e}")))?;
        let loopback = addr.ip().to_canonical().is_loopback();
        let router = web::router_with_overview(
            o.log_directory.clone(),
            loopback.then_some(address.as_str()),
            web::OverviewSettings::new(o.price_file.as_deref(), pool, client),
        );
        Some((listener, router, addr))
    } else {
        None
    };
    if !addr.ip().is_loopback() {
        eprintln!(
            "warning: listen address is not loopback; put TLS, access control, and protected debug logs in front of this proxy"
        );
    }
    eprintln!("codex-pass listening on http://{addr} with {count} auth file(s)");
    let web = web.map(|(listener, router, addr)| {
        if !addr.ip().to_canonical().is_loopback() {
            eprintln!("warning: the web listener exposes logs and quota reset credit redemption without authentication. Restrict access to this address.");
        }
        eprintln!("request logs available at http://{addr}");
        (listener, router)
    });
    if o.codex {
        eprintln!(
            "Codex entry enabled at /codex (no local API key check). /v1 requires a configured Bearer key."
        );
    }
    if let Some(p) = &o.debug_path {
        eprintln!("detailed debug logging enabled at {}", p.display());
    }
    if let Some(p) = &o.log_directory {
        eprintln!(
            "request usage logging enabled at {}",
            p.join("codex-pass.sqlite").display()
        );
    }
    eprintln!(
        "upstream write-idle, response-header and read-idle timeout: {}s (0 disables); maximum request body: {} MiB",
        o.upstream_timeout.as_secs(),
        o.max_body_bytes >> 20
    );
    Ok(supervisor::Server {
        listener,
        router,
        web,
        usage: store,
    })
}
