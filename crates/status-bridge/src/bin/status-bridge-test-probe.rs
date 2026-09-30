use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpStream};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn decode_hex(value: &str) -> Result<Vec<u8>, String> {
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("hex payload has odd length".to_owned());
    }
    pairs
        .iter()
        .map(|pair| {
            let text = std::str::from_utf8(pair).map_err(|error| error.to_string())?;
            u8::from_str_radix(text, 16).map_err(|error| error.to_string())
        })
        .collect()
}

fn argument<'a>(arguments: &'a [String], index: usize, name: &str) -> Result<&'a str, String> {
    arguments
        .get(index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing {name}"))
}

fn run() -> Result<(), String> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let action = argument(&arguments, 0, "action")?;
    match action {
        "read-one" => {
            let mut file =
                File::open(argument(&arguments, 1, "path")?).map_err(|error| error.to_string())?;
            let mut byte = [0_u8; 1];
            file.read_exact(&mut byte)
                .map_err(|error| error.to_string())?;
        }
        "cat" => {
            let mut file =
                File::open(argument(&arguments, 1, "path")?).map_err(|error| error.to_string())?;
            std::io::copy(&mut file, &mut std::io::stdout()).map_err(|error| error.to_string())?;
        }
        "open-write" => {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(argument(&arguments, 1, "path")?)
                .map_err(|error| error.to_string())?;
        }
        "write-file" => {
            let path = argument(&arguments, 1, "path")?;
            let bytes = decode_hex(argument(&arguments, 2, "hex payload")?)?;
            fs::write(path, bytes).map_err(|error| error.to_string())?;
        }
        "create-fixture" => {
            let path = Path::new(argument(&arguments, 1, "path")?);
            let parent = path
                .parent()
                .ok_or_else(|| "fixture has no parent".to_owned())?;
            let mut builder = DirBuilder::new();
            builder.mode(0o750);
            builder.create(parent).map_err(|error| error.to_string())?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o640)
                .open(path)
                .map_err(|error| error.to_string())?;
            file.write_all(b"public\n")
                .map_err(|error| error.to_string())?;
            file.set_permissions(fs::Permissions::from_mode(0o640))
                .map_err(|error| error.to_string())?;
        }
        "unix-connect" => {
            UnixStream::connect(argument(&arguments, 1, "socket path")?)
                .map_err(|error| error.to_string())?;
        }
        "unix-request" => {
            let mut stream = UnixStream::connect(argument(&arguments, 1, "socket path")?)
                .map_err(|error| error.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .map_err(|error| error.to_string())?;
            let payload = decode_hex(argument(&arguments, 2, "hex payload")?)?;
            stream
                .write_all(&payload)
                .map_err(|error| error.to_string())?;
            stream
                .shutdown(Shutdown::Write)
                .map_err(|error| error.to_string())?;
            std::io::copy(&mut stream, &mut std::io::stdout())
                .map_err(|error| error.to_string())?;
        }
        "unlink" => {
            fs::remove_file(argument(&arguments, 1, "path")?).map_err(|error| error.to_string())?;
        }
        "replace-socket" => {
            let replacement = argument(&arguments, 1, "replacement path")?;
            let target = argument(&arguments, 2, "target path")?;
            let listener = UnixListener::bind(replacement).map_err(|error| error.to_string())?;
            fs::rename(replacement, target).map_err(|error| error.to_string())?;
            drop(listener);
        }
        "http-get" => {
            let port = argument(&arguments, 1, "port")?;
            let path = argument(&arguments, 2, "HTTP path")?;
            let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
                .map_err(|error| error.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|error| error.to_string())?;
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            )
            .map_err(|error| error.to_string())?;
            std::io::copy(&mut stream, &mut std::io::stdout())
                .map_err(|error| error.to_string())?;
        }
        _ => return Err(format!("unknown probe action: {action}")),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("probe failed: {error}");
            ExitCode::FAILURE
        }
    }
}
