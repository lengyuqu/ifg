use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::batch::observe::records::full_oid;
use crate::batch::run_record::{BuildIdentity, RunRecord};

use super::{build_command, hash_file, observe, transcript, FACT_TIMEOUT, TIMEOUT};

const LABEL: &str = "dev.ifg.collab.run";

pub(super) fn run(root: &Path, home: &Path, target: &Path, record: &mut RunRecord) {
    let mut build = BuildIdentity {
        binary_sha256: None,
        binary_source: None,
        image_id: None,
        server_commit: None,
        server_dirty: None,
    };
    run_scenario(root, home, target, record, &mut build);
    record.build = Some(build);
}

fn run_scenario(
    root: &Path,
    home: &Path,
    target: &Path,
    record: &mut RunRecord,
    build: &mut BuildIdentity,
) {
    let Some((image, expected_commit)) = baseline(root) else {
        record.reasons.push("CANDIDATE_BASELINE_INVALID".into());
        return;
    };
    let Some(docker) = Docker::local(root) else {
        record.reasons.push("LOCAL_DOCKER_UNAVAILABLE".into());
        return;
    };
    if docker
        .text(&["image", "inspect", "--format", "{{.Id}}", &image])
        .as_deref()
        != Some(&image)
    {
        record.reasons.push("PINNED_LOCAL_IMAGE_UNAVAILABLE".into());
        return;
    }

    let mut command = build_command(root, target, "cargo");
    command.args([
        "build",
        "--locked",
        "--offline",
        "-p",
        "ifg",
        "--bin",
        "ifg",
    ]);
    // A new private target and an explicit target directory keep pre-existing binaries
    // and the user's cross-compilation setting out of the observed run.
    fixed_host(&mut command);
    let output = observe(command, TIMEOUT);
    record.steps.push(transcript::step(
        "build_binary",
        output.code,
        output.bytes(),
        &[],
    ));
    if !output.passed() {
        return;
    }
    let binary = target
        .join("debug")
        .join(if cfg!(windows) { "ifg.exe" } else { "ifg" });
    let Some(digest) = hash_file(&binary) else {
        record.reasons.push("CANDIDATE_BINARY_UNAVAILABLE".into());
        return;
    };
    build.binary_sha256 = Some(digest.clone());
    build.binary_source = Some("candidate_build".into());

    let Some(container) = Container::start(docker, home, &record.run_id, &image) else {
        record.reasons.push("DISPOSABLE_SERVER_UNAVAILABLE".into());
        return;
    };
    let actual_image =
        container
            .docker
            .text(&["inspect", "--format", "{{.Image}}", &container.name]);
    let exact_image = actual_image.as_deref() == Some(&image);
    record.steps.push(transcript::step(
        "image_identity",
        Some(i32::from(!exact_image)),
        actual_image.as_deref().map(str::as_bytes),
        &[],
    ));
    if !exact_image {
        return;
    }
    build.image_id = actual_image;

    let Some(port) = container.port() else {
        record
            .reasons
            .push("DISPOSABLE_LOOPBACK_PORT_UNAVAILABLE".into());
        return;
    };
    if !healthy(port) {
        record.reasons.push("DISPOSABLE_SERVER_NOT_READY".into());
        return;
    }
    let mut command = build_command(root, target, "cargo");
    fixed_host(&mut command);
    let target_name = match record.selection.as_str() {
        "collab-context" => "collab_context",
        "collab-registry" => "p2_collab_registry",
        _ => {
            record.reasons.push("E2E_SELECTION_UNSUPPORTED".into());
            return;
        }
    };
    command.args([
        "test",
        "--locked",
        "--offline",
        "-p",
        "ifg-e2e",
        "--test",
        target_name,
        "--",
        "--ignored",
        "--show-output",
        "--format",
        "pretty",
        "--color",
        "never",
        "--test-threads=1",
    ]);
    command
        .env("IFG_E2E_URL", format!("http://127.0.0.1:{port}"))
        .env("IFG_E2E_BUILD_COMMIT", &expected_commit)
        .env("IFG_E2E_EXPECT_BUILD_COMMIT", &expected_commit)
        .env("IFG_E2E_EXPECTED_COMMIT", &expected_commit)
        .env("CARGO_BIN_EXE_ifg", &binary);
    let output = observe(command, TIMEOUT);
    let measured = transcript::step("e2e", output.code, output.bytes(), &[]);
    let live = observed_server_identity(output.bytes(), &expected_commit);
    let required = measured.counts.as_ref().map_or(0, |counts| counts.passed);
    let verified = output.passed()
        && required > 0
        && live > 0
        && (record.selection != "collab-context" || live == required);
    record.steps.push(transcript::step(
        "server_identity",
        verified.then_some(0),
        verified.then_some(expected_commit.as_bytes()),
        &[],
    ));
    if verified {
        build.server_commit = Some(expected_commit);
        build.server_dirty = Some(false);
    } else {
        record
            .reasons
            .push("LIVE_SERVER_BUILD_IDENTITY_UNVERIFIED".into());
    }
    record.steps.push(measured);
    if hash_file(&binary).as_deref() != Some(&digest) {
        record.reasons.push("CLI_BINARY_CHANGED_DURING_RUN".into());
    }
}

fn fixed_host(command: &mut Command) {
    command.env_remove("CARGO_BUILD_TARGET");
}

fn observed_server_identity(output: Option<&[u8]>, expected: &str) -> u64 {
    let Some(text) = output.and_then(|bytes| std::str::from_utf8(bytes).ok()) else {
        return 0;
    };
    let mut observed = 0;
    for line in text.lines().map(str::trim) {
        if let Some(commit) = line
            .strip_prefix("build_commit=")
            .or_else(|| line.strip_prefix("IronForge build_commit="))
        {
            if commit.strip_suffix(" build_dirty=false") != Some(expected) {
                return 0;
            }
            observed += 1;
        }
    }
    observed
}

fn baseline(root: &Path) -> Option<(String, String)> {
    let manifest = fs::read_to_string(root.join("Cargo.toml"))
        .ok()?
        .parse::<toml::Table>()
        .ok()?;
    let metadata = manifest.get("workspace")?.get("metadata")?.get("ifg")?;
    let image = metadata.get("ironforge_image_id")?.as_str()?;
    let digest = image.strip_prefix("sha256:")?;
    let commit = metadata.get("ironforge_reported_commit")?.as_str()?;
    (digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && full_oid(commit))
    .then(|| (image.into(), commit.into()))
}

struct Docker<'a> {
    root: &'a Path,
    socket: String,
}

impl<'a> Docker<'a> {
    fn local(root: &'a Path) -> Option<Self> {
        let mut command = super::cargo_command(root, "docker");
        command.args([
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ]);
        let output = observe(command, FACT_TIMEOUT);
        let socket = std::str::from_utf8(output.bytes()?).ok()?.trim();
        let local_socket = socket
            .strip_prefix("unix://")
            .is_some_and(|path| Path::new(path).is_absolute())
            || socket.starts_with("npipe:////./pipe/");
        (output.passed() && local_socket && !socket.chars().any(char::is_control)).then(|| Self {
            root,
            socket: socket.into(),
        })
    }

    fn command(&self) -> Command {
        let mut command = super::cargo_command(self.root, "docker");
        command.args(["--host", &self.socket]);
        command
    }

    fn text(&self, args: &[&str]) -> Option<String> {
        let mut command = self.command();
        command.args(args);
        let output = observe(command, FACT_TIMEOUT);
        let text = std::str::from_utf8(output.bytes()?).ok()?.trim();
        output.passed().then(|| text.to_owned())
    }
}

struct Container<'a> {
    docker: Docker<'a>,
    name: String,
}

impl<'a> Container<'a> {
    fn start(docker: Docker<'a>, home: &Path, id: &str, image: &str) -> Option<Self> {
        let name = format!("ifg-collab-{id}");
        let container = Self { docker, name };
        let secret = super::random_id("e2e").ok()?;
        let file = home.join("server.env");
        fs::write(&file, format!("IRONFORGE_JWT_SECRET={secret}\n")).ok()?;
        let mut command = container.docker.command();
        command
            .args([
                "run",
                "--detach",
                "--pull=never",
                "--name",
                &container.name,
                "--label",
                &format!("{LABEL}={}", container.name),
                "--publish",
                "127.0.0.1::8080",
                "--tmpfs",
                "/data:rw,exec,mode=1777",
                "--env-file",
            ])
            .arg(&file)
            .arg(image);
        let output = observe(command, FACT_TIMEOUT);
        output.passed().then_some(container)
    }

    fn port(&self) -> Option<u16> {
        let binding = self.docker.text(&["port", &self.name, "8080/tcp"])?;
        let port = binding.strip_prefix("127.0.0.1:")?.parse::<u16>().ok()?;
        (port > 0).then_some(port)
    }
}

impl Drop for Container<'_> {
    fn drop(&mut self) {
        let format = format!("{{{{index .Config.Labels \"{LABEL}\"}}}}");
        if self
            .docker
            .text(&["inspect", "--format", &format, &self.name])
            .as_deref()
            == Some(&self.name)
        {
            let _ = self
                .docker
                .text(&["rm", "--force", "--volumes", &self.name]);
        }
    }
}

fn healthy(port: u16) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let retry = Duration::from_secs(1);
    let deadline = Instant::now() + FACT_TIMEOUT;
    while Instant::now() < deadline {
        let ready = (|| {
            let mut stream = TcpStream::connect_timeout(&address, retry).ok()?;
            stream.set_read_timeout(Some(retry)).ok()?;
            stream.set_write_timeout(Some(retry)).ok()?;
            stream
                .write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")
                .ok()?;
            let mut line = [0; 12];
            stream.read_exact(&mut line).ok()?;
            Some(&line == b"HTTP/1.1 200" || &line == b"HTTP/1.0 200")
        })()
        .unwrap_or(false);
        if ready {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::observed_server_identity;

    #[test]
    fn validates_live_build_lines_for_both_selected_scenarios() {
        let oid = "74c4c6bfe1d9615e355b846c63058a030c19ed15";
        let transcript = format!(
            "build_commit={oid} build_dirty=false\nIronForge build_commit={oid} build_dirty=false\n"
        );
        assert_eq!(
            observed_server_identity(Some(transcript.as_bytes()), oid),
            2
        );
        assert_eq!(
            observed_server_identity(Some(transcript.as_bytes()), &"d".repeat(40)),
            0
        );
        let dirty = format!("{transcript}build_commit={oid} build_dirty=true\n");
        assert_eq!(observed_server_identity(Some(dirty.as_bytes()), oid), 0);
    }
}
