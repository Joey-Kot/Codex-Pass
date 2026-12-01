use crate::account::MODELS_CLIENT_VERSION;
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    path::PathBuf,
    time::Duration,
};

pub enum Command {
    Proxy(ProxyOptions),
    Report(ReportOptions),
    Account(AccountOptions),
}

pub struct ProxyOptions {
    pub api_keys: Vec<String>,
    pub auth_files: Vec<PathBuf>,
    pub listen: String,
    pub web_listen: Option<String>,
    pub debug_path: Option<PathBuf>,
    pub log_directory: Option<PathBuf>,
    pub price_file: Option<PathBuf>,
    pub codex: bool,
    pub restart_interval: Duration,
    pub upstream_timeout: Duration,
    pub max_body_bytes: usize,
}

pub struct ReportOptions {
    pub command: String,
    pub log_directory: PathBuf,
    pub time_range: String,
    pub human: bool,
    pub price_file: Option<PathBuf>,
    pub ascending: bool,
    pub num: Option<usize>,
    pub models: Vec<String>,
}

pub struct AccountOptions {
    pub command: String,
    pub auth_files: Vec<PathBuf>,
    pub reset_number: Option<usize>,
    pub client_version: String,
}

#[derive(Debug)]
pub struct CliExit {
    pub code: i32,
    pub text: String,
}

type Options = BTreeMap<String, OsString>;
type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

const DEFAULT_PROXY_LISTEN: &str = "127.0.0.1:7777";
const COMMON: &[&str] = &["codexpass-sqlite", "time", "human", "price"];
const PROXY: &[&str] = &[
    "codexpass-debug",
    "listen",
    "key",
    "codex",
    "scheduled-restart",
    "upstream-timeout",
    "max-request-body",
];
const REQ: &[&str] = &["asc", "desc", "num", "models"];
const COMMANDS: &[&str] = &["sum", "req", "models", "quota", "reset"];

pub fn parse(args: Vec<OsString>) -> Result<Command, CliExit> {
    parse_with_env(&args, &|name| env::var_os(name))
}

fn parse_with_env(args: &[OsString], env: Env<'_>) -> Result<Command, CliExit> {
    let mut flags = Options::new();
    let (rest, terminated) = parse_flags(args, "", &mut flags)?;
    let command = rest
        .first()
        .and_then(|name| name.to_str())
        .filter(|s| !terminated && COMMANDS.contains(s));
    let Some(command) = command else {
        return proxy(&flags, rest, env).map(Command::Proxy);
    };
    if let Some(name) = flags.keys().find(|name| PROXY.contains(&name.as_str())) {
        return Err(error(format!("--{name} is only available in proxy mode")));
    }
    if matches!(command, "reset" | "quota" | "models") {
        if let Some(name) = flags.keys().next() {
            return Err(error(format!("--{name} is unavailable with {command}")));
        }
        let (paths, _) = parse_flags(&rest[1..], command, &mut flags)?;
        return account(command, flags, paths, env).map(Command::Account);
    }
    let (extra, _) = parse_flags(&rest[1..], command, &mut flags)?;
    if !extra.is_empty() {
        return Err(error(format!(
            "{command} does not accept positional arguments"
        )));
    }
    report(command, &flags, env).map(Command::Report)
}

fn parse_flags<'a>(
    args: &'a [OsString],
    command: &str,
    flags: &mut Options,
) -> Result<(&'a [OsString], bool), CliExit> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        if arg == "--" {
            return Ok((&args[i..], true));
        }
        if arg == "-" || !arg.as_encoded_bytes().starts_with(b"-") {
            return Ok((&args[i - 1..], false));
        }
        if arg == "--help" {
            return Err(CliExit {
                code: 0,
                text: help(command),
            });
        }
        let bytes = arg.as_encoded_bytes();
        if !bytes.starts_with(b"--") {
            return Err(usage_error(
                command,
                format!("invalid option {arg:?} (use -- for long options)"),
            ));
        }
        let equals = bytes.iter().position(|&c| c == b'=');
        let name = std::str::from_utf8(&bytes[2..equals.unwrap_or(bytes.len())])
            .map_err(|_| usage_error(command, format!("invalid option {arg:?}")))?;
        // SAFETY: the slice is from this OsStr and starts immediately after ASCII '='.
        let value = equals.map(|i| unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[i + 1..]) });
        let allowed = match command {
            "" => COMMON.contains(&name) || PROXY.contains(&name),
            "sum" => COMMON.contains(&name),
            "req" => COMMON.contains(&name) || REQ.contains(&name),
            "models" => name == "client-version",
            _ => false,
        };
        if !allowed {
            return Err(usage_error(command, format!("unknown option --{name}")));
        }
        let boolean = matches!(name, "codex" | "human" | "asc" | "desc");
        let value = match value {
            Some(v) => v,
            None if boolean => OsStr::new("true"),
            None => {
                let v = args.get(i).ok_or_else(|| {
                    usage_error(command, format!("option --{name} requires a value"))
                })?;
                i += 1;
                v
            }
        };
        let invalid = |msg| {
            usage_error(
                command,
                format!("invalid value {value:?} for --{name}: {msg}"),
            )
        };
        let value: OsString = if matches!(name, "codexpass-sqlite" | "codexpass-debug" | "price") {
            value.to_owned()
        } else {
            let text = value
                .to_str()
                .ok_or_else(|| invalid("expected UTF-8 text"))?;
            if boolean {
                match text {
                    "1" | "t" | "T" | "TRUE" | "true" | "True" => "true".into(),
                    "0" | "f" | "F" | "FALSE" | "false" | "False" => "false".into(),
                    _ => return Err(invalid("expected a boolean")),
                }
            } else if matches!(
                name,
                "scheduled-restart" | "upstream-timeout" | "max-request-body" | "num"
            ) {
                parse_flag_integer(text)
                    .ok_or_else(|| invalid("expected an integer"))?
                    .to_string()
                    .into()
            } else {
                if name == "models" && text.split(',').any(|s| s.trim().is_empty()) {
                    return Err(invalid("model names must not be empty"));
                }
                value.to_owned()
            }
        };
        flags.insert(name.to_owned(), value);
    }
    Ok((&[], false))
}

// Flags accept base prefixes and digit separators; environment variables use decimal integers.
fn parse_flag_integer(s: &str) -> Option<i64> {
    let (sign, s) = if let Some(s) = s.strip_prefix('-') {
        ("-", s)
    } else {
        ("", s.strip_prefix('+').unwrap_or(s))
    };
    let (base, digits, prefix) = match s.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, &s[2..], true),
        [b'0', b'b' | b'B', ..] => (2, &s[2..], true),
        [b'0', b'o' | b'O', ..] => (8, &s[2..], true),
        [b'0', ..] => (8, s, false),
        _ => (10, s, false),
    };
    if digits.ends_with('_')
        || (!prefix && digits.starts_with('_'))
        || digits.contains("__")
        || !digits.chars().all(|c| c == '_' || c.is_digit(base))
    {
        return None;
    }
    i64::from_str_radix(&format!("{sign}{}", digits.replace('_', "")), base).ok()
}

fn string_flag<'a>(flags: &'a Options, name: &str) -> Option<&'a str> {
    flags.get(name).and_then(|s| s.to_str())
}

fn selected(flags: &Options, name: &str) -> bool {
    flags.get(name).is_some_and(|s| s == "true")
}

fn text_option(flags: &Options, name: &str, env_name: &str, env: Env<'_>) -> String {
    string_flag(flags, name)
        .map(str::to_owned)
        .or_else(|| env(env_name).map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

fn path_option(flags: &Options, name: &str, env_name: &str, env: Env<'_>) -> Option<PathBuf> {
    flags
        .get(name)
        .cloned()
        .or_else(|| env(env_name))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn price_file(flags: &Options, env: Env<'_>) -> Option<PathBuf> {
    path_option(flags, "price", "CODEXPASS_PRICE", env)
        .filter(|path| !path.to_string_lossy().trim().is_empty())
}

fn auth_paths(paths: &[OsString], env: Env<'_>) -> Vec<PathBuf> {
    if !paths.is_empty() {
        return paths.iter().map(PathBuf::from).collect();
    }
    env("CODEXPASS_AUTH_FILE")
        .into_iter()
        .flat_map(|s| env::split_paths(&s).collect::<Vec<_>>())
        .filter(|path| !path.to_string_lossy().trim().is_empty())
        .collect()
}

struct Limit {
    flag: &'static str,
    env: &'static str,
    unit: &'static str,
    min: i64,
    max: i64,
    default: i64,
}

fn limit(flags: &Options, env: Env<'_>, limit: Limit) -> Result<u64, CliExit> {
    let value = text_option(flags, limit.flag, limit.env, env);
    let n = if value.trim().is_empty() {
        limit.default
    } else {
        value.trim().parse::<i64>().map_err(|_| {
            let kind = if limit.min == 0 {
                "non-negative"
            } else {
                "positive"
            };
            usage_error(
                "",
                format!(
                    "{} must be a {kind} integer number of {}",
                    limit.env, limit.unit
                ),
            )
        })?
    };
    if !(limit.min..=limit.max).contains(&n) {
        return Err(usage_error(
            "",
            format!(
                "--{} or {} must be between {} and {} {}",
                limit.flag, limit.env, limit.min, limit.max, limit.unit
            ),
        ));
    }
    Ok(n as u64)
}

fn proxy(flags: &Options, paths: &[OsString], env: Env<'_>) -> Result<ProxyOptions, CliExit> {
    let seconds = limit(
        flags,
        env,
        Limit {
            flag: "upstream-timeout",
            env: "CODEXPASS_UPSTREAM_TIMEOUT",
            unit: "seconds",
            min: 0,
            max: i64::MAX / 1_000_000_000,
            default: 300,
        },
    )?;
    let mib = limit(
        flags,
        env,
        Limit {
            flag: "max-request-body",
            env: "CODEXPASS_MAX_REQUEST_BODY",
            unit: "MiB",
            min: 1,
            max: (i64::MAX >> 20).min((usize::MAX >> 20) as i64),
            default: 128,
        },
    )?;
    let minutes = limit(
        flags,
        env,
        Limit {
            flag: "scheduled-restart",
            env: "CODEXPASS_SCHEDULED_RESTART",
            unit: "minutes",
            min: 0,
            max: i64::MAX / 60_000_000_000,
            default: 60,
        },
    )?;
    let key_list = text_option(flags, "key", "CODEXPASS_KEY", env);
    let api_keys: Vec<_> = key_list.split(',').map(|s| s.trim().to_owned()).collect();
    if api_keys.iter().any(String::is_empty) {
        return Err(usage_error(
            "",
            "provide one or more comma-separated, non-empty API keys with --key or CODEXPASS_KEY",
        ));
    }
    let auth_files = auth_paths(paths, env);
    if auth_files.is_empty() {
        return Err(usage_error(
            "",
            "at least one Codex auth file is required (pass paths or set CODEXPASS_AUTH_FILE)",
        ));
    }
    let listen = string_flag(flags, "listen")
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            env("CODEXPASS_PROXY_LISTEN")
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_PROXY_LISTEN.to_owned());
    let web_listen = env("CODEXPASS_WEB_ENABLE")
        .is_some_and(|v| v == "true")
        .then(|| {
            env("CODEXPASS_WEB_LISTEN")
                .map(|s| s.to_string_lossy().trim().to_owned())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "127.0.0.1:8888".to_owned())
        });
    Ok(ProxyOptions {
        api_keys,
        auth_files,
        listen,
        web_listen,
        codex: selected(flags, "codex"),
        max_body_bytes: (mib as usize) << 20,
        restart_interval: Duration::from_secs(minutes * 60),
        upstream_timeout: Duration::from_secs(seconds),
        log_directory: path_option(flags, "codexpass-sqlite", "CODEXPASS_SQLITE", env)
            .filter(|p| !p.to_string_lossy().trim().is_empty()),
        debug_path: path_option(flags, "codexpass-debug", "CODEXPASS_DEBUG", env),
        price_file: price_file(flags, env),
    })
}

fn report(command: &str, flags: &Options, env: Env<'_>) -> Result<ReportOptions, CliExit> {
    let ascending = selected(flags, "asc");
    if ascending && selected(flags, "desc") {
        return Err(error("--asc and --desc cannot be used together"));
    }
    let num = string_flag(flags, "num")
        .map(|s| {
            s.parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| error("--num must be a positive integer"))
        })
        .transpose()?;
    let log_directory = path_option(flags, "codexpass-sqlite", "CODEXPASS_SQLITE", env)
        .filter(|p| !p.to_string_lossy().trim().is_empty())
        .ok_or_else(|| {
            usage_error(
                command,
                format!("{command} requires --codexpass-sqlite DIR or CODEXPASS_SQLITE"),
            )
        })?;
    Ok(ReportOptions {
        command: command.into(),
        log_directory,
        ascending,
        num,
        time_range: string_flag(flags, "time").unwrap_or_default().to_owned(),
        human: selected(flags, "human"),
        price_file: price_file(flags, env),
        models: string_flag(flags, "models")
            .map(|s| s.split(',').map(|m| m.trim().to_owned()).collect())
            .unwrap_or_default(),
    })
}

fn account(
    command: &str,
    flags: Options,
    mut paths: &[OsString],
    env: Env<'_>,
) -> Result<AccountOptions, CliExit> {
    let mut reset_number = None;
    if command == "reset"
        && let Some(s) = paths.first().and_then(|v| v.to_str())
    {
        let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            reset_number = Some(
                s.parse::<i64>()
                    .ok()
                    .filter(|&n| n > 0)
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| error("reset number must be a positive integer"))?,
            );
            paths = &paths[1..];
        }
    }
    let auth_files = auth_paths(paths, env);
    if auth_files.is_empty() {
        return Err(usage_error(
            command,
            format!(
                "{command} requires at least one Codex auth file (pass paths or set CODEXPASS_AUTH_FILE)"
            ),
        ));
    }
    Ok(AccountOptions {
        command: command.into(),
        auth_files,
        reset_number,
        client_version: string_flag(&flags, "client-version")
            .filter(|v| !v.is_empty())
            .unwrap_or(MODELS_CLIENT_VERSION)
            .into(),
    })
}

fn error(message: impl AsRef<str>) -> CliExit {
    CliExit {
        code: 2,
        text: format!("error: {}\n", message.as_ref()),
    }
}

fn usage_error(command: &str, message: impl AsRef<str>) -> CliExit {
    let mut exit = error(message);
    exit.text.push_str(&help(command));
    exit
}

fn help(command: &str) -> String {
    let path_sep = if cfg!(windows) { ";" } else { ":" };
    let paths = format!(
        "CODEXPASS_AUTH_FILE supplies default auth paths separated by {path_sep:?}. Positional paths override it.\n"
    );
    const COMMON_HELP: &str = "
Common options (before or after sum or req):
  --codexpass-sqlite DIR     SQLite usage log directory (defaults to CODEXPASS_SQLITE)
  --time RANGE               START,END or 2m/1h/2d/1w/3M/1y (m for minutes, M for months)
  --human                    Format counts with compact K/M/B units
  --price FILE               Override built-in model prices with JSON (overrides CODEXPASS_PRICE)
";
    const REQUEST_HELP: &str = "
Request options (after req):
  --asc                      Sort oldest first
  --desc                     Sort newest first (default)
  --num N                    Maximum number of requests
  --models MODEL[,MODEL...]  Filter by exact model names
";
    match command {
        "sum" | "req" => {
            let (extra, description, req) = if command == "req" { (" [--asc | --desc] [--num N] [--models MODEL[,MODEL...]]", "Print request counts and individual request logs, newest first by default.", REQUEST_HELP) } else { ("", "Print SQLite request usage summary.", "") };
            format!("Usage: codex-pass [common options] {command} [--codexpass-sqlite DIR] [--time RANGE] [--human] [--price FILE]{extra}\n\n{description}\n{COMMON_HELP}{req}")
        }
        "quota" => format!("Usage: codex-pass quota [AUTH_FILE ...]\nShow weekly Codex quota usage.\n{paths}"),
        "reset" => format!("Usage: codex-pass reset [N] [AUTH_FILE ...]\nList usage limit resets, or redeem the available reset numbered N (starting at 1) after confirmation.\n{paths}"),
        "models" => format!("Usage: codex-pass models [--client-version VERSION] [AUTH_FILE ...]\n{paths}  --client-version VERSION   Codex model catalog client version (default \"{MODELS_CLIENT_VERSION}\")\n"),
        _ => format!("Usage: codex-pass [common options] <command> [command arguments]
       codex-pass [common options] [proxy options] [AUTH_FILE ...]

Transparent Codex Responses API proxy listening on {DEFAULT_PROXY_LISTEN} by default.

Commands:
  sum                        Print SQLite request usage summary
  req                        Print individual request logs
  quota [AUTH_FILE ...]      Show weekly Codex quota usage
  reset [N] [AUTH_FILE ...]  List usage limit resets or redeem reset N
  models [--client-version VERSION] [AUTH_FILE ...]   List account model catalogs

{paths}{COMMON_HELP}
Proxy options:
  --key KEY[,KEY...]         Local Bearer keys (defaults to CODEXPASS_KEY)
  --listen ADDRESS           Listen address (overrides CODEXPASS_PROXY_LISTEN)
  --codex                    Enable /codex for Codex with ChatGPT login, without local key checks
  --codexpass-debug FILE     JSON Lines debug log (defaults to CODEXPASS_DEBUG)
  --scheduled-restart MINUTES  Restart after interval and one minute without requests (default 60, 0 disables, CODEXPASS_SCHEDULED_RESTART)
  --upstream-timeout SECONDS Upstream write-idle, response-header and read-idle timeout (default 300, 0 disables, CODEXPASS_UPSTREAM_TIMEOUT)
  --max-request-body MIB     Maximum request size, including after decompression (default 128, CODEXPASS_MAX_REQUEST_BODY)

Set CODEXPASS_WEB_ENABLE=true to serve SQLite request logs in a browser.
CODEXPASS_WEB_LISTEN sets the web listen address (default 127.0.0.1:8888).
The dashboard and CLI reports estimate costs using built-in model prices by default.
"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_test(args: &[&str], vars: &[(&str, &str)]) -> Result<Command, CliExit> {
        parse_with_env(
            &args.iter().map(OsString::from).collect::<Vec<_>>(),
            &|name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, val)| OsString::from(val))
            },
        )
    }

    #[test]
    fn proxy_precedence_and_terminator() {
        let args = [
            "--scheduled-restart=0",
            "--max-request-body=8",
            "--codexpass-debug=",
            "--codexpass-sqlite=",
            "--",
            "sum",
        ];
        let env = [
            ("CODEXPASS_SCHEDULED_RESTART", "bad"),
            ("CODEXPASS_KEY", "a, b"),
            ("CODEXPASS_SQLITE", "usage"),
            ("CODEXPASS_DEBUG", "debug"),
            ("CODEXPASS_AUTH_FILE", "env.json"),
        ];
        let Command::Proxy(p) = parse_test(&args, &env).unwrap() else {
            panic!()
        };
        assert_eq!(p.api_keys, ["a", "b"]);
        assert_eq!(p.auth_files, [PathBuf::from("sum")]);
        assert_eq!(p.listen, "127.0.0.1:7777");
        assert_eq!(p.restart_interval, Duration::ZERO);
        assert_eq!(p.max_body_bytes, 8 << 20);
        assert!(p.debug_path.is_none() && p.log_directory.is_none());
    }

    #[test]
    fn price_table_path_is_shared_by_proxy_and_reports() {
        let env = [
            ("CODEXPASS_WEB_ENABLE", "true"),
            ("CODEXPASS_PRICE", "env.json"),
            ("CODEXPASS_KEY", "key"),
            ("CODEXPASS_AUTH_FILE", "auth.json"),
            ("CODEXPASS_SQLITE", "logs"),
        ];
        for args in [&[][..], &["req"][..], &["sum"][..]] {
            for (flag, expected) in [
                (None, Some("env.json")),
                (Some("--price=cli.json"), Some("cli.json")),
                (Some("--price="), None),
            ] {
                let mut args = args.to_vec();
                args.extend(flag);
                let path = match parse_test(&args, &env).unwrap() {
                    Command::Proxy(options) => options.price_file,
                    Command::Report(options) => options.price_file,
                    Command::Account(_) => panic!(),
                };
                assert_eq!(path, expected.map(PathBuf::from));
            }
        }
    }

    #[test]
    fn web_listener_requires_opt_in() {
        let args = ["--key=local", "auth.json"];
        for (vars, expected) in [
            (&[][..], None),
            (&[("CODEXPASS_WEB_LISTEN", "localhost:9999")][..], None),
            (&[("CODEXPASS_WEB_ENABLE", "false")][..], None),
            (
                &[("CODEXPASS_WEB_ENABLE", "true")][..],
                Some("127.0.0.1:8888"),
            ),
            (
                &[
                    ("CODEXPASS_WEB_ENABLE", "true"),
                    ("CODEXPASS_WEB_LISTEN", " [::1]:9999 "),
                ][..],
                Some("[::1]:9999"),
            ),
        ] {
            let Command::Proxy(options) = parse_test(&args, vars).unwrap() else {
                panic!()
            };
            assert_eq!(options.web_listen.as_deref(), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn accepts_os_native_paths_and_equals_values() {
        use std::os::unix::ffi::OsStringExt;
        let file = OsString::from_vec(vec![b'a', 0xff]);
        let mut sqlite = OsString::from("--codexpass-sqlite=");
        sqlite.push(&file);
        let args = vec!["--key=x".into(), sqlite, file.clone()];
        let Command::Proxy(options) = parse_with_env(&args, &|_| None).unwrap() else {
            panic!()
        };
        assert_eq!(options.log_directory, Some(PathBuf::from(&file)));
        assert_eq!(options.auth_files, [PathBuf::from(&file)]);
    }

    #[test]
    fn report_flags_and_scope() {
        let args = [
            "--time=1h",
            "--human",
            "req",
            "--time",
            "2d",
            "--human=false",
            "--num",
            "2",
            "--asc",
            "--models",
            "one, two",
        ];
        let Command::Report(r) = parse_test(
            &args,
            &[
                ("CODEXPASS_SQLITE", "data"),
                ("CODEXPASS_UPSTREAM_TIMEOUT", "bad"),
            ],
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(r.time_range, "2d");
        assert!(r.ascending && !r.human);
        assert_eq!(r.models, ["one", "two"]);
        assert_eq!(r.num, Some(2));
        for args in [
            &["--key", "x", "sum"][..],
            &["req", "--asc", "--desc"],
            &["req", "--models=x,"],
            &["sum", "--num=10"],
            &["--time", "1h", "quota", "auth.json"],
        ] {
            assert_eq!(parse_test(args, &[]).err().unwrap().code, 2);
        }
    }

    #[test]
    fn limits_and_account_operands() {
        for args in [
            ["--upstream-timeout", "9223372037"],
            ["--scheduled-restart", "153722868"],
            ["--max-request-body", "0"],
        ] {
            assert!(
                parse_test(&args, &[])
                    .err()
                    .unwrap()
                    .text
                    .contains("must be between")
            );
        }
        let Command::Account(a) = parse_test(
            &["reset", "2"],
            &[("CODEXPASS_AUTH_FILE", "file with spaces")],
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(a.reset_number, Some(2));
        assert_eq!(a.auth_files, [PathBuf::from("file with spaces")]);
        assert!(parse_test(&["reset", "--", "-1", "file"], &[]).is_err());
        assert!(
            parse_test(&["models", "--help"], &[])
                .err()
                .unwrap()
                .text
                .contains("--client-version")
        );
    }
}
