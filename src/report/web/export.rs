use super::{
    Criteria, ENTRY_COLUMNS, Entry, Expired, OUTCOMES, Search, Snapshots, performance, store,
};
use crate::report::{cache_hit, format, request_time};
use anyhow::{Context, Result};
use axum::{
    Extension,
    body::Body,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::BytesMut;
use rusqlite::{Row, params_from_iter};
use std::{
    fmt::Write,
    fs::File,
    io::{self, BufWriter, Seek, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::AsyncReadExt;

const BUFFER_SIZE: usize = 32 * 1024;

#[derive(Clone, Copy)]
enum Format {
    Csv,
    Markdown,
}

pub(super) async fn csv(
    State(directory): State<Option<PathBuf>>,
    Extension(snapshots): Extension<Arc<Snapshots>>,
    Query(search): Query<Search>,
) -> Response {
    export(directory, search, Format::Csv, snapshots).await
}

pub(super) async fn markdown(
    State(directory): State<Option<PathBuf>>,
    Extension(snapshots): Extension<Arc<Snapshots>>,
    Query(search): Query<Search>,
) -> Response {
    export(directory, search, Format::Markdown, snapshots).await
}

async fn export(
    directory: Option<PathBuf>,
    search: Search,
    format: Format,
    snapshots: Arc<Snapshots>,
) -> Response {
    let Some(directory) = directory else {
        return (StatusCode::CONFLICT, "SQLite logging is off").into_response();
    };
    let criteria = match search.criteria() {
        Ok(criteria) => criteria,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let result = tokio::task::spawn_blocking(move || {
        prepare_file(&directory, &search, criteria, format, &snapshots)
    })
    .await
    .context("web log export task failed")
    .and_then(|result| result);
    let (file, length) = match result {
        Ok(file) => file,
        Err(error) if error.is::<Expired>() => {
            return (StatusCode::GONE, error.to_string()).into_response();
        }
        Err(error) => {
            eprintln!("web log export error: {error:#}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Unable to export request logs",
            )
                .into_response();
        }
    };
    let body = Body::from_stream(futures_util::stream::try_unfold(
        tokio::fs::File::from_std(file),
        |mut file| async move {
            let mut chunk = BytesMut::with_capacity(BUFFER_SIZE);
            let read = file.read_buf(&mut chunk).await?;
            Ok::<_, io::Error>((read > 0).then(|| (chunk.freeze(), file)))
        },
    ));
    let (content_type, disposition) = match format {
        Format::Csv => (
            "text/csv; charset=utf-8",
            "attachment; filename=\"request-logs.csv\"",
        ),
        Format::Markdown => (
            "text/markdown; charset=utf-8",
            "inline; filename=\"request-logs.md\"",
        ),
    };
    let length = length.to_string();
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CONTENT_LENGTH, length.as_str()),
        ],
        body,
    )
        .into_response()
}

fn prepare_file(
    directory: &Path,
    search: &Search,
    mut criteria: Criteria,
    format: Format,
    snapshots: &Snapshots,
) -> Result<(File, u64)> {
    // Finish reading SQLite before the client starts consuming the body. A slow
    // download then holds only this anonymous file, which closes with the body.
    let mut file = BufWriter::with_capacity(BUFFER_SIZE, tempfile::tempfile()?);
    let mut db = store::read_only(directory)?;
    let tx = db.transaction()?;
    snapshots.restore(&tx, search, &mut criteria)?;
    let mut line = match format {
        Format::Csv => format!("{ENTRY_COLUMNS},tps\r\n"),
        Format::Markdown => MARKDOWN_HEADER.to_owned(),
    };
    file.write_all(line.as_bytes())?;
    {
        let mut statement = tx.prepare(&criteria.entries_sql())?;
        let mut rows = statement.query(params_from_iter(criteria.bindings))?;
        while let Some(row) = rows.next()? {
            line.clear();
            match format {
                Format::Csv => csv_row(&mut line, row)?,
                Format::Markdown => markdown_row(&mut line, &Entry::from_row(row)?),
            }
            file.write_all(line.as_bytes())?;
        }
    }
    tx.commit()?;
    let mut file = file.into_inner()?;
    let length = file.stream_position()?;
    file.rewind()?;
    Ok((file, length))
}

fn csv_row(output: &mut String, row: &Row<'_>) -> Result<()> {
    for index in 0..row.as_ref().column_count() {
        if index > 0 {
            output.push(',');
        }
        match row.get_ref(index)? {
            rusqlite::types::ValueRef::Null => {}
            rusqlite::types::ValueRef::Integer(value) => write!(output, "{value}")?,
            field => csv_text(output, field.as_str()?),
        }
    }
    output.push(',');
    let tps = performance::tokens_per_second(
        row.get("started_at_ms")?,
        row.get("finished_at_ms")?,
        row.get("first_token_ms")?,
        row.get("output_tokens")?,
    );
    if tps.is_some() {
        output.push_str(&performance::format_tps(tps));
    }
    output.push_str("\r\n");
    Ok(())
}

fn csv_text(output: &mut String, value: &str) {
    output.push('"');
    if value.trim_start().starts_with(['=', '+', '-', '@']) || value.starts_with(['\t', '\r', '\n'])
    {
        output.push('\'');
    }
    output.push_str(&value.replace('"', "\"\""));
    output.push('"');
}

const MARKDOWN_HEADER: &str = concat!(
    "| Request ID | Started | Endpoint | Model | Outcome | Error | Reasoning effort | Duration |",
    " TPS | TTFT (ms) | Input | Cached input | Cache writes | Output | Reasoning | Cache hit |\n",
    "| --- | --- | --- | --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
);

fn markdown_row(output: &mut String, entry: &Entry) {
    let started = request_time(entry.started_at).unwrap_or_else(|_| "-".into());
    let outcome = OUTCOMES
        .iter()
        .find(|(value, _)| *value == entry.outcome)
        .map_or(entry.outcome.as_str(), |(_, label)| *label);
    for value in [
        entry.request_id.as_str(),
        &started,
        &entry.endpoint,
        entry.model.as_deref().unwrap_or("(unknown)"),
        outcome,
        entry.error.as_deref().unwrap_or("-"),
        entry.effort.as_deref().unwrap_or("-"),
    ] {
        output.push_str("| ");
        markdown_text(output, value);
        output.push(' ');
    }
    write!(
        output,
        "| {} ",
        format::duration(entry.started_at, entry.finished_at)
    )
    .unwrap();
    let tps = entry.tps().map_or_else(
        || "-".to_owned(),
        |value| performance::format_tps(Some(value)),
    );
    write!(output, "| {tps} ").unwrap();
    for value in [
        entry.first_token_ms,
        entry.input,
        entry.cached,
        entry.cache_write,
        entry.output,
        entry.reasoning,
    ] {
        match value {
            Some(number) => write!(output, "| {number} ").unwrap(),
            None => output.push_str("| - "),
        }
    }
    writeln!(output, "| {} |", cache_hit(entry.input, entry.cached)).unwrap();
}

fn markdown_text(output: &mut String, value: &str) {
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // GFM splits table cells before processing inline markup.
            '|' => output.push_str("&#124;"),
            '\\' => output.push_str("&#92;"),
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '\r' | '\n' => {
                if c == '\r' {
                    chars.next_if_eq(&'\n');
                }
                output.push_str("<br>");
            }
            '*' | '_' | '~' | '`' | '[' | ']' => {
                output.push('\\');
                output.push(c);
            }
            c if c.is_control() => output.push(' '),
            c => output.push(c),
        }
    }
}
