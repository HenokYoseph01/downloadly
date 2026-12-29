mod downloader;
mod interrupt;
mod partial;
mod progress;

use std::env;
use std::path::Path;
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if !(1..=2).contains(&args.len()) {
        eprintln!("Usage: linuxidm URL [OUTPUT]");
        return ExitCode::from(2);
    }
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
    let result = downloader::download(url, output, |bytes, size, offset, finished| {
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
