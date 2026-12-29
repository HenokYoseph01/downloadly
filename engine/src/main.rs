mod downloader;
mod interrupt;
mod partial;
mod progress;

use std::env;
use std::path::Path;
use std::process::ExitCode;

const MAX_CONNECTIONS: usize = 16;

fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<(Vec<std::ffi::OsString>, usize)> {
    let mut args = args.into_iter();
    let mut positional = Vec::new();
    let mut count = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            positional.extend(args);
            break;
        } else if arg == "--connections" && count.is_none() {
            count = Some(args.next()?.to_str()?.parse().ok()?);
        } else if arg.as_encoded_bytes().starts_with(b"-") {
            return None;
        } else {
            positional.push(arg);
        }
    }
    let count = count.unwrap_or(1);
    ((1..=MAX_CONNECTIONS).contains(&count) && (1..=2).contains(&positional.len()))
        .then_some((positional, count))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some((args, connections)) = parse_args(env::args_os().skip(1)) else {
        eprintln!("Usage: linuxidm URL [OUTPUT] [--connections 1-{MAX_CONNECTIONS}]");
        return ExitCode::from(2);
    };
    let Some(url) = args[0].to_str() else {
        eprintln!("URL must be valid UTF-8");
        return ExitCode::from(2);
    };
    let output = match args.get(1) {
        Some(path) => Path::new(path),
        None => Path::new(default_name(url)),
    };

    if let Err(error) = interrupt::install() {
        eprintln!("Could not set up Ctrl+C: {error}");
        return ExitCode::FAILURE;
    }
    let mut progress = progress::Progress::new();
    let result = downloader::download(url, output, connections, |bytes, size, offset, finished| {
        progress.update(bytes, size, offset, finished);
    })
    .await;
    drop(progress);
    match result {
        Ok(bytes) => {
            println!("Saved {bytes} bytes to {}", output.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{}: {error}", output.display());
            if error.kind() == std::io::ErrorKind::Interrupted {
                return ExitCode::from(130);
            }
            ExitCode::FAILURE
        }
    }
}

fn default_name(url: &str) -> &str {
    let base = url.split(['?', '#']).next().unwrap_or_default();
    let path = base
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'));
    match path.and_then(|(_, path)| path.rsplit('/').next()) {
        None | Some("" | "." | "..") => "download",
        Some(name) => name,
    }
}

#[test]
fn ignores_query_strings_and_fragments() {
    assert_eq!(default_name("https://example.org/a.zip?q=/b#c"), "a.zip");
    assert_eq!(default_name("https://example.org"), "download");
    assert_eq!(default_name("https://example.org/"), "download");
}

#[test]
fn parses_connection_limit() {
    let parse = |args: &str| parse_args(args.split_whitespace().map(Into::into)).map(|(_, n)| n);
    assert_eq!(parse("url"), Some(1));
    assert_eq!(parse("url file --connections 8"), Some(8));
    assert_eq!(parse("--connections 2 url"), Some(2));
    for invalid in ["0", "17", "abc", "-1", ""] {
        assert_eq!(parse(&format!("url --connections {invalid}")), None);
    }
}
