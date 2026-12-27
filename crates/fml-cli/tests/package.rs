//! Exercise package installation and reuse without contacting a public registry.

use flate2::{Compression, write::GzEncoder};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const MAP: &str = r#"/// url = 'http://example.org/StructureMap/convert'
/// name = 'convert'
uses "http://example.org/StructureDefinition/Record" alias Record as source
uses "http://hl7.org/fhir/StructureDefinition/Patient" alias Patient as target
group Main(source src : Record, target tgt : Patient) {
  src.identifier -> tgt.id "identifier";
}
"#;

fn archive() -> Vec<u8> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let manifest = json!({
        "name":"example.records", "version":"1.0.0", "fhirVersions":["5.0.0"],
        "dependencies":{}, "canonical":"http://example.org"
    });
    let definition = json!({
        "resourceType":"StructureDefinition", "id":"Record", "name":"Record",
        "kind":"logical", "type":"Record", "status":"active", "abstract":false,
        "url":"http://example.org/StructureDefinition/Record",
        "snapshot":{"element":[
            {"path":"Record"},
            {"path":"Record.identifier","min":0,"max":"1","type":[{"code":"id"}]}
        ]}
    });
    for (path, resource) in [
        ("package/package.json", manifest),
        ("package/StructureDefinition-Record.json", definition),
    ] {
        let bytes = resource.to_string();
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        tar.append_data(&mut header, path, bytes.as_bytes())
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn serve(listener: TcpListener) {
    let address = listener.local_addr().unwrap();
    let metadata = json!({
        "name":"example.records", "dist-tags":{"latest":"1.0.0"},
        "versions":{"1.0.0":{
            "name":"example.records", "version":"1.0.0", "fhirVersions":["5.0.0"],
            "dependencies":{}, "dist":{"tarball":format!("http://{address}/records.tgz")}
        }}
    })
    .to_string();
    let package = archive();
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(error) => panic!("{error}"),
        };
        // Accepted sockets can inherit nonblocking mode on macOS. A client
        // may connect before sending the first line of the HTTP request.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
        let request = lines.next().unwrap();
        for line in lines {
            if line.is_empty() {
                break;
            }
        }
        let (kind, body) = match request.split_whitespace().nth(1).unwrap() {
            "/example.records" => ("application/json", metadata.as_bytes()),
            "/records.tgz" => ("application/gzip", package.as_slice()),
            _ => panic!("unexpected request: {request}"),
        };
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        stream.write_all(body).unwrap();
        if kind == "application/gzip" {
            return;
        }
    }
    panic!("package download timed out");
}

#[test]
fn installs_a_package_and_checks_again_without_the_registry() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::fs::write(
        root.join("fcm.toml"),
        format!(
            r#"
packages = []
[registry]
url = "http://{address}/"
fallbacks = []
[storage]
cache_dir = "cache"
packages_dir = "packages"
"#
        ),
    )
    .unwrap();
    let registry = thread::spawn(move || serve(listener));
    let check = |text: &str| {
        std::fs::write(root.join("map.fml"), text).unwrap();
        Command::new(env!("CARGO_BIN_EXE_fml"))
            .current_dir(root)
            .env_remove("FCM_REGISTRY_URL")
            .env_remove("FCM_REGISTRY_TOKEN")
            .env("FCM_CACHE_DIR", root.join("cache"))
            .env("FCM_PACKAGES_DIR", root.join("packages"))
            .env("NO_PROXY", "127.0.0.1")
            .args([
                "check",
                "map.fml",
                "--package",
                "example.records@1.0.0",
                "--format",
                "json",
            ])
            .output()
            .unwrap()
    };
    let first = check(MAP);
    assert!(first.status.success(), "{first:?}");
    registry.join().unwrap();

    // The registry is gone. A type error on the local model proves that its definition was loaded.
    let second = check(&MAP.replace("src.identifier", "src.unknown"));
    assert!(!second.status.success(), "{second:?}");
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("has no element `unknown`"),
        "{second:?}"
    );
}
