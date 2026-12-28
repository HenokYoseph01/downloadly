use std::env;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if !(1..=2).contains(&args.len()) {
        eprintln!("Usage: linuxidm URL [OUTPUT]");
        return ExitCode::from(2);
    }

    let url = args[0].to_string_lossy();
    let output = match args.get(1) {
        Some(path) => Path::new(path),
        None => Path::new(default_name(&url)),
    };

    match download(&url, output) {
        Ok(bytes) => {
            println!("Saved {bytes} bytes to {}", output.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{}: {error}", output.display());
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

fn download(url: &str, output: &Path) -> io::Result<u64> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(io::Error::other("expected an HTTP or HTTPS URL"));
    }
    if output.try_exists()? {
        return Err(io::Error::other("destination already exists"));
    }

    let mut partial = output.as_os_str().to_owned();
    partial.push(".part");
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .open(&partial)?;

    let result = fetch(url, &mut file).and_then(|bytes| {
        file.sync_all()?;
        // A hard link publishes the completed file without replacing a racing writer.
        fs::hard_link(&partial, output)?;
        Ok(bytes)
    });
    if let Err(error) = fs::remove_file(&partial) {
        eprintln!("Could not remove {partial:?}: {error}");
    }
    result
}

fn fetch(url: &str, file: &mut File) -> io::Result<u64> {
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--globoff",
            "--proto",
            "=http,https",
            "--connect-timeout",
            "30",
            "--url",
        ])
        .arg(url)
        .stdout(Stdio::piped())
        .spawn()?;

    let stream = child.stdout.take().expect("stdout was piped");
    let interactive = io::stderr().is_terminal();
    let start = Instant::now();
    let mut last_update = Duration::ZERO;
    let result = copy_stream(stream, file, |bytes| {
        let elapsed = start.elapsed();
        if interactive && elapsed - last_update >= Duration::from_millis(250) {
            eprint!("\r{}   ", progress_line(bytes, elapsed));
            last_update = elapsed;
        }
    });
    if !last_update.is_zero() {
        eprintln!();
    }
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let bytes = result?;
    if !status.success() {
        return Err(io::Error::other(format!("curl failed with {status}")));
    }
    if interactive {
        eprintln!("{}", progress_line(bytes, start.elapsed()));
    }
    Ok(bytes)
}

fn progress_line(bytes: u64, elapsed: Duration) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    let seconds = elapsed.as_secs_f64().max(0.001);
    format!(
        "{bytes} bytes received | {:.2} MiB/s average",
        mib / seconds
    )
}

fn copy_stream(
    mut source: impl Read,
    mut destination: impl Write,
    mut on_progress: impl FnMut(u64),
) -> io::Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            return Ok(total);
        }
        destination.write_all(&buffer[..count])?;
        total += count as u64;
        on_progress(total);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_average_speed_in_binary_units() {
        assert_eq!(
            progress_line(1_048_576, Duration::from_millis(500)),
            "1048576 bytes received | 2.00 MiB/s average"
        );
    }

    #[test]
    fn ignores_query_strings_and_fragments() {
        assert_eq!(default_name("https://example.org/a.zip?q=/b#c"), "a.zip");
        assert_eq!(default_name("https://example.org"), "download");
        assert_eq!(default_name("https://example.org/"), "download");
    }

    #[test]
    fn copies_a_short_final_chunk_without_stale_bytes() {
        let input = vec![42; 64 * 1024 + 3];
        let mut output = Vec::new();
        let mut updates = Vec::new();
        let bytes =
            copy_stream(input.as_slice(), &mut output, |total| updates.push(total)).unwrap();
        assert_eq!(updates, [65536, 65539]);
        assert_eq!(bytes, input.len() as u64);
        assert_eq!(output.len(), input.len());
        assert_eq!(output, input);
    }
}
