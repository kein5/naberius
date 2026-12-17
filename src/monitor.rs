use crate::{
    graph::Graph,
    recorder::{Kind, Op, Record, Recorder, Window},
    report::{Manifest, StatisticsReason, Stop},
};
use rustix::{net::sockopt::socket_peercred, process::getuid};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{SocketAddr, UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

fn failed(e: impl std::fmt::Display) -> (u8, String) {
    (1, e.to_string())
}
fn precondition(e: impl std::fmt::Display) -> (u8, String) {
    (4, e.to_string())
}

fn pw_dump_error(err: io::Error) -> (u8, String) {
    match err.kind() {
        io::ErrorKind::NotFound => failed(
            "Could not start pw-dump. Install the PipeWire command-line tools and check your PATH.",
        ),
        io::ErrorKind::PermissionDenied => failed(
            "Permission denied starting pw-dump. Check which pw-dump your PATH selects and whether you have execute permission.",
        ),
        _ => failed(format!("pw-dump: {err}")),
    }
}

const SECOND: i64 = 1_000_000_000;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);

fn spawn_dump_reader(read: impl FnOnce() + Send + 'static) -> Result<(), (u8, String)> {
    thread::Builder::new()
        .spawn(read)
        .map_err(|err| failed(format!("Could not start the pw-dump reader ({err}).")))?;
    Ok(())
}

fn read_doctor_snapshot(mut stdout: impl Read) -> Result<Vec<u8>, (u8, String)> {
    let mut bytes = Vec::new();
    stdout.read_to_end(&mut bytes).map_err(|err| {
        failed(format!(
            "{}. Run pw-dump -N in the same session to check the PipeWire connection.",
            BatchError::Read(err.kind()).describe("snapshot")
        ))
    })?;
    Ok(bytes)
}

fn doctor_snapshot() -> Result<Vec<u8>, (u8, String)> {
    let mut child = Monitor(
        pw_dump_command()
            .arg("-N")
            .stdout(Stdio::piped())
            .spawn()
            .map_err(pw_dump_error)?,
    );
    // Drain the pipe while pw-dump runs. Either EOF or process exit can come first.
    let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
    let stdout = child.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    spawn_dump_reader(move || {
        let _ = tx.send(read_doctor_snapshot(stdout));
    })?;
    let timeout = || {
        precondition(
            "Timed out waiting for pw-dump -N. Check the PipeWire connection and retry naberius doctor.",
        )
    };
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|err| match err {
            mpsc::RecvTimeoutError::Timeout => timeout(),
            mpsc::RecvTimeoutError::Disconnected => failed("Could not read the PipeWire snapshot."),
        })??;
    loop {
        if let Some(status) = child.0.try_wait().map_err(failed)? {
            if status.success() {
                return Ok(bytes);
            }
            return Err(precondition(format!(
                "pw-dump -N failed ({status}). Run pw-dump -N in the same session to check the PipeWire connection."
            )));
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(timeout)?;
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

fn target_error(details: &mut crate::inspector::Details, snapshot: Value) -> (u8, String) {
    // Preserve the original error string for clients that already decode it.
    let error = precondition(&snapshot);
    details.target_selection = Some(snapshot);
    error
}

// Decode one registry entry at a time so the raw snapshot and a full tree
// of decoded PipeWire properties do not have to coexist.
fn parse_snapshot(bytes: &[u8]) -> serde_json::Result<Option<Graph>> {
    use serde::de::{Deserializer, SeqAccess, Visitor};

    struct Snapshot;
    impl<'de> Visitor<'de> for Snapshot {
        type Value = Option<Graph>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a PipeWire registry array")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
            let mut graph = Graph::default();
            let mut ready = false;
            while let Some(entry) = entries.next_element::<Value>()? {
                ready |= graph.update([entry]);
            }
            Ok(ready.then_some(graph))
        }
    }

    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let graph = decoder.deserialize_seq(Snapshot)?;
    decoder.end()?;
    Ok(graph)
}

pub fn doctor(target: Option<&str>, details: &mut crate::inspector::Details) -> crate::Outcome {
    let bytes = doctor_snapshot()?;
    let graph = parse_snapshot(&bytes).map_err(|err| {
        if err.is_eof() {
            if bytes.trim_ascii().is_empty() {
                return failed(
                    "pw-dump -N returned no snapshot. Check the PipeWire connection in this session.",
                );
            }
            return failed(format!(
                "Incomplete PipeWire snapshot from pw-dump -N at line {}. Check that the output ends with a complete JSON array.",
                err.line()
            ));
        }
        // Serde type errors can quote private values from the snapshot.
        failed(format!(
            "Invalid PipeWire snapshot from pw-dump at line {}, column {}. Check that pw-dump -N returns a JSON array.",
            err.line(),
            err.column()
        ))
    })?;
    drop(bytes);
    let Some(graph) = graph else {
        return Err(precondition(
            "No usable registry entries in the PipeWire snapshot. Run pw-dump -N in the same session to check the connection.",
        ));
    };
    let mut result = graph.doctor(target);
    match refused_session_ids() {
        Ok(ids) => result["remnants"] = json!({"refused_session_ids": ids}),
        Err(err) => result["remnants_error"] = Value::String(err.to_string()),
    }
    if target.is_some() && !matches!(result["nodes"].as_array(), Some(nodes) if nodes.len() == 1) {
        return Err(target_error(details, result));
    }
    Ok(result)
}

fn path_too_long(err: &io::Error) -> bool {
    err.raw_os_error() == Some(rustix::io::Errno::NAMETOOLONG.raw_os_error())
}

fn session_directory(create: bool) -> io::Result<PathBuf> {
    let runtime = PathBuf::from(
        env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::other("missing XDG_RUNTIME_DIR"))?,
    );
    if !runtime.is_absolute() {
        return Err(io::Error::other("XDG_RUNTIME_DIR must be an absolute path"));
    }
    let path = runtime.join("naberius");
    let session_error = |err: io::Error| {
        if path_too_long(&err) {
            return io::Error::other(SOCKET_PATH_TOO_LONG);
        }
        // A missing child under a valid runtime directory just means no session.
        if err.kind() == io::ErrorKind::NotADirectory
            || (err.kind() == io::ErrorKind::NotFound && !runtime.is_dir())
        {
            io::Error::other("XDG_RUNTIME_DIR must point to an existing directory")
        } else if err.kind() == io::ErrorKind::NotFound {
            err
        } else {
            io::Error::new(
                err.kind(),
                format!(
                    "Cannot access $XDG_RUNTIME_DIR/naberius ({err}). Check the runtime directory and its permissions."
                ),
            )
        }
    };
    if create
        && let Err(e) = fs::DirBuilder::new().mode(0o700).create(&path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(session_error(e));
    }
    let meta = path.symlink_metadata().map_err(session_error)?;
    let unsafe_dir = |reason: &str| {
        io::Error::other(format!(
            "unsafe session directory: $XDG_RUNTIME_DIR/naberius {reason}"
        ))
    };
    if !meta.is_dir() {
        return Err(unsafe_dir(
            "must be a directory and cannot be a symbolic link.",
        ));
    }
    if meta.uid() != getuid().as_raw() {
        return Err(unsafe_dir("must be owned by the current user."));
    }
    if meta.mode() & 0o777 != 0o700 {
        return Err(unsafe_dir("must have permissions 0700."));
    }
    Ok(path)
}
const REQUEST: &[u8] = b"1 dropout\n";
fn read_mark_request(mut stream: &UnixStream, deadline: Instant) -> io::Result<bool> {
    // A per-read timeout alone lets a slow sender stall the monitoring loop.
    let mut request = [0; REQUEST.len() + 1];
    let mut used = 0;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        stream.set_read_timeout(Some(remaining))?;
        let n = stream.read(&mut request[used..])?;
        if n == 0 {
            return Ok(used == REQUEST.len() && Instant::now() <= deadline);
        }
        used += n;
        if !REQUEST.starts_with(&request[..used]) {
            return Ok(false);
        }
    }
}

const SOCKET_PATH_TOO_LONG: &str = "Session socket path is too long. Set XDG_RUNTIME_DIR to a shorter absolute path to the same directory for diagnose, mark and doctor.";

fn session_id(entry: &fs::DirEntry) -> Option<u32> {
    let name = entry.file_name();
    crate::inspector::parse_session(name.to_str()?.strip_suffix(".sock")?).ok()
}

fn refused_session_ids() -> io::Result<Vec<u32>> {
    let mut ids = Vec::new();
    let dir = match session_directory(false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ids),
        Err(e) => return Err(e),
    };
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some(id) = session_id(&entry) else {
            continue;
        };
        if !entry.file_type()?.is_socket() {
            continue;
        }
        // A probe sends no mark request. A full queue still has a listener.
        if let Err(err) = try_connect_session(&entry.path()) {
            match err.kind() {
                io::ErrorKind::ConnectionRefused => ids.push(id),
                _ if path_too_long(&err) => return Err(io::Error::other(SOCKET_PATH_TOO_LONG)),
                io::ErrorKind::NotFound | io::ErrorKind::WouldBlock => (),
                io::ErrorKind::PermissionDenied => {
                    return Err(io::Error::new(
                        err.kind(),
                        format!(
                            "Permission denied checking session {id}. Check the ownership and permissions of its socket in $XDG_RUNTIME_DIR/naberius."
                        ),
                    ));
                }
                _ => return Err(err),
            }
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

fn connect_session(
    dir: &Path,
    session: Option<u32>,
    details: &mut crate::inspector::Details,
) -> Result<UnixStream, (u8, String)> {
    let mut selected = None;
    let mut saw_refusal = false;
    let mut ids = Vec::new();
    let mut check = |id, path: &Path, kind: io::Result<fs::FileType>| {
        // A symlink to a live socket must not count as a second session.
        match kind {
            Ok(kind) if kind.is_socket() => (),
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(failed(err)),
        }
        // A killed monitor leaves its socket behind. Never unlink a path that
        // another session could have rebound while we were checking it.
        match try_connect_session(path) {
            Ok(stream) => {
                ids.push(id);
                selected = Some(stream);
            }
            // A full accept queue still belongs to a running session.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => ids.push(id),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                if session.is_some() {
                    return Err(precondition(format!(
                        "Session {id} refused the connection. No mark was sent. Check that naberius diagnose is running and use the ID shown after 'Ready, session'."
                    )));
                }
                saw_refusal = true;
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if path_too_long(&e) => {
                return Err(failed(SOCKET_PATH_TOO_LONG));
            }
            Err(e) => {
                return Err(precondition(format!(
                    "Could not connect to session {id} ({e}). No mark was sent. Check the ID shown after 'Ready, session' in naberius diagnose and select it with --session."
                )));
            }
        }
        Ok(())
    };
    if let Some(id) = session {
        let path = dir.join(format!("{id}.sock"));
        check(id, &path, path.symlink_metadata().map(|m| m.file_type()))?;
    } else {
        for entry in fs::read_dir(dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let Some(id) = session_id(&entry) else {
                continue;
            };
            check(id, &entry.path(), entry.file_type())?;
        }
    }
    if ids.len() > 1 {
        ids.sort_unstable();
        let ids = details.available_session_ids.insert(ids);
        return Err(precondition(std::fmt::from_fn(|f| {
            write!(
                f,
                "No mark was sent. Select one running session with --session (available IDs: {}",
                ids[0]
            )?;
            for id in &ids[1..] {
                write!(f, ", {id}")?;
            }
            f.write_str(")")
        })));
    }
    selected.ok_or_else(|| match ids.first() {
        Some(id) => precondition(format!(
            "Session {id} is busy. No mark was sent. Try again shortly. A later mark will have a new timestamp."
        )),
        None if saw_refusal => precondition(
            "No running session found. One or more session sockets refused the connection. No mark was sent. Start naberius diagnose and wait for 'Ready, session' before marking a dropout.",
        ),
        None => missing_session(session),
    })
}

fn try_connect_session(path: &Path) -> io::Result<UnixStream> {
    use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    net::connect(&socket, &SocketAddrUnix::new(path)?)?;
    let stream = UnixStream::from(socket);
    // Only discovery is nonblocking. The reply uses a read timeout.
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn missing_session(session: Option<u32>) -> (u8, String) {
    match session {
        Some(id) => precondition(format!(
            "No running session matches --session {id}. No mark was sent. Check the ID shown after 'Ready, session' in naberius diagnose."
        )),
        None => precondition(
            "No running session found. No mark was sent. Start naberius diagnose and wait for 'Ready, session' before marking a dropout.",
        ),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum MarkReply {
    Accepted {
        mark_id: u64,
        requested_ns: [i64; 2],
    },
    Rejected {
        error: String,
    },
}

struct MarkReplyReader {
    stream: UnixStream,
    deadline: Instant,
}

impl Read for MarkReplyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(remaining))?;
        let n = self.stream.read(buf)?;
        if Instant::now() > self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(n)
    }
}

fn valid_rejection(reason: &str) -> bool {
    // Unicode line separators and bidi controls are outside char::is_control.
    !reason.trim().is_empty()
        && !reason.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{2028}' | '\u{2029}' | '\u{061c}' | '\u{200e}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

fn unconfirmed_mark(reason: &str) -> (u8, String) {
    failed(format!(
        "{reason}. The mark may have been accepted. Check for 'Saved mark' in naberius diagnose before retrying. An accepted retry creates a separate mark with a new timestamp."
    ))
}

fn read_mark_reply(reader: impl Read) -> crate::Outcome {
    const LIMIT: u64 = 1024;
    let mut bytes = Vec::new();
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| match err.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                unconfirmed_mark(if bytes.is_empty() {
                    "Timed out waiting for the mark reply"
                } else {
                    "Timed out waiting for the mark reply to finish"
                })
            }
            _ => unconfirmed_mark(&format!("Could not read the mark reply ({err})")),
        })?;
    let invalid = || unconfirmed_mark("Invalid mark reply from the monitoring session");
    if bytes.len() > LIMIT as usize {
        return Err(unconfirmed_mark(&format!(
            "The mark reply exceeds the {LIMIT}-byte limit"
        )));
    }
    if bytes.is_empty() {
        return Err(unconfirmed_mark(
            "The monitoring session closed the connection without a mark reply",
        ));
    }
    let reply: MarkReply = serde_json::from_slice(&bytes).map_err(|err| {
        if err.is_eof() {
            unconfirmed_mark("Incomplete mark reply from the monitoring session")
        } else {
            invalid()
        }
    })?;
    match reply {
        MarkReply::Rejected { error } if valid_rejection(&error) => Err(precondition(error)),
        MarkReply::Accepted {
            mark_id,
            requested_ns,
        } if mark_id > 0 && crate::inspector::valid_requested_window(requested_ns) => {
            Ok(json!(reply))
        }
        _ => Err(invalid()),
    }
}

pub fn mark(session: Option<u32>, details: &mut crate::inspector::Details) -> crate::Outcome {
    let dir = session_directory(false).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => missing_session(session),
        _ => failed(err),
    })?;
    request_mark(connect_session(&dir, session, details)?)
}

fn request_mark(mut stream: UnixStream) -> crate::Outcome {
    // The monitor requires the entire request and EOF. Closing the stream after
    // a failed shutdown can still deliver EOF for a complete request.
    stream.write_all(REQUEST).map_err(|err| {
        failed(format!(
            "Could not write the mark request ({err}). No mark was sent. Check that naberius diagnose is still running."
        ))
    })?;
    stream.shutdown(std::net::Shutdown::Write).map_err(|err| {
        unconfirmed_mark(&format!(
            "Could not finish sending the mark request ({err})"
        ))
    })?;
    read_mark_reply(MarkReplyReader {
        stream,
        deadline: Instant::now() + Duration::from_secs(3),
    })
}
struct Session {
    path: PathBuf,
    listener: UnixListener,
    file_id: (u64, u64),
}

impl Session {
    fn bind(path: PathBuf) -> io::Result<Self> {
        // The absolute runtime path comes from the environment and cannot contain NUL.
        let addr = SocketAddr::from_pathname(&path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, SOCKET_PATH_TOO_LONG))?;
        let listener = UnixListener::bind_addr(&addr).map_err(|err| {
            if err.kind() == io::ErrorKind::AddrInUse {
                io::Error::new(
                    err.kind(),
                    "The session socket path is already in use. Run naberius diagnose again to try a new session ID.",
                )
            } else {
                err
            }
        })?;
        // The listener fd and the filesystem socket have different inodes.
        let meta = path.symlink_metadata()?;
        if !meta.file_type().is_socket() {
            return Err(io::Error::other("session socket was replaced"));
        }
        let socket = Self {
            path,
            listener,
            file_id: (meta.dev(), meta.ino()),
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))?;
        socket.listener.set_nonblocking(true)?;
        Ok(socket)
    }

    fn accept_mark_client(&self) -> Result<Option<UnixStream>, String> {
        let stream = match self.listener.accept() {
            Ok((stream, _)) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(format!("Could not accept mark requests ({err})")),
        };
        let peer = socket_peercred(&stream)
            .map_err(|err| format!("Could not verify mark client credentials ({err})"))?;
        Ok((peer.uid == getuid()).then_some(stream))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Best effort: a different session may have rebound this path.
        if let Ok(meta) = self.path.symlink_metadata()
            && meta.file_type().is_socket()
            && (meta.dev(), meta.ino()) == self.file_id
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn pw_dump_command() -> Command {
    use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal};
    use std::os::unix::process::CommandExt;

    let parent = getpid();
    let mut command = Command::new("pw-dump");
    // Raw PipeWire diagnostics can include private details from the local session.
    command.stdin(Stdio::null()).stderr(Stdio::null());
    // SAFETY: Only issue Linux syscalls and construct errors from errno in the
    // child between fork and exec. No allocation or locking is permitted here.
    unsafe {
        command.pre_exec(move || {
            set_parent_process_death_signal(Some(Signal::KILL))?;
            // The parent may already have exited before we armed the signal.
            if getppid() != Some(parent) {
                return Err(rustix::io::Errno::SRCH.into());
            }
            Ok(())
        });
    }
    command
}

struct Monitor(Child);
impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_capture_file(
    dir: &Path,
    name: &str,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    // Keep local captures private even if a file leaves its staging directory.
    fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(name))
        .and_then(|mut file| write(&mut file))
        .map_err(|err| io::Error::new(err.kind(), format!("could not write {name} ({err})")))
}

fn save(
    out: &Path,
    w: Window,
    target_object_id: Option<u64>,
    requested: [i64; 2],
    stop: Stop,
) -> io::Result<()> {
    // Strip trailing / and /. so the link check sees the final entry itself.
    if out.components().as_path().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the --out directory is now a symbolic link. Start naberius diagnose with a new --out directory",
        ));
    }
    let destination = out.join(w.id.to_string());
    let occupied = || {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "the destination already exists and was left untouched. Start naberius diagnose with a new --out directory for the next capture",
        )
    };
    // Skip writing a full window for a known conflict, even a dangling symlink.
    // NOREPLACE below still protects against entries created during the write.
    if destination.symlink_metadata().is_ok() {
        return Err(occupied());
    }
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(out)
        .map_err(|err| {
            // tempfile includes the private staging path in its diagnostic.
            let kind = err.kind();
            let message = match kind {
                io::ErrorKind::NotFound => "the --out directory no longer exists. Restart naberius diagnose with a new output directory".to_owned(),
                io::ErrorKind::NotADirectory => "part of the --out path is no longer a directory. Restart naberius diagnose with a new output directory".to_owned(),
                _ => format!("could not create a temporary directory ({kind}). Check that the --out directory still exists and is writable."),
            };
            io::Error::new(kind, message)
        })?;
    let mut gaps = 0;
    write_capture_file(temp.path(), "events.jsonl", |file| {
        let mut writer = BufWriter::new(file);
        for event in w.events {
            gaps += u64::from(event.kind == Kind::Gap);
            serde_json::to_writer(&mut writer, &event)?;
            writeln!(writer)?;
        }
        writer.flush()
    })?;
    let manifest = Manifest {
        schema_version: 1,
        mark_id: w.id,
        target_object_id,
        requested_ns: requested,
        actual_ns: [w.start, w.end],
        stats_available: false,
        statistics_reason: Some(StatisticsReason::Unsupported),
        gaps,
        stop,
    };
    write_capture_file(temp.path(), "manifest.json", |file| {
        file.write_all(&serde_json::to_vec(&manifest)?)
    })?;
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        temp.path(),
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|err| {
        if err == rustix::io::Errno::EXIST {
            occupied()
        } else {
            err.into()
        }
    })?;
    // After publication the staging name may belong to someone else.
    // Keep automatic cleanup only on the error paths above.
    let _ = temp.keep();
    Ok(())
}

enum MonitorLoss {
    Target,
    Subscription,
    UpdateError(BatchError),
    Overflow,
}

impl MonitorLoss {
    fn gap(&self, time: i64) -> Record {
        let op = match self {
            Self::Overflow => Op::Overflow,
            Self::Target | Self::Subscription | Self::UpdateError(_) => Op::Lost,
        };
        // A pw-dump batch can yield zero or many events on the monitored path.
        Record::new(time, Kind::Gap, op, 0)
    }
}

fn monitor_stop(loss: Option<MonitorLoss>, interrupted: bool) -> Option<(Stop, u8, String)> {
    // A recorded loss takes precedence even if Ctrl+C arrives during shutdown.
    if let Some(loss) = loss {
        let message = match loss {
            MonitorLoss::Target => {
                "The monitored target disappeared or was replaced. Run naberius doctor to select the current node".into()
            }
            MonitorLoss::UpdateError(err) => format!(
                "{}. Run naberius doctor to check the PipeWire connection", err.describe("update")
            ),
            MonitorLoss::Subscription => {
                "The pw-dump subscription ended. Run naberius doctor to check the PipeWire connection".into()
            }
            MonitorLoss::Overflow => {
                "The PipeWire notification queue filled. Retry when there are fewer audio changes".into()
            }
        };
        Some((Stop::Disconnected, 1, message))
    } else if interrupted {
        Some((Stop::Interrupted, 130, "interrupted".into()))
    } else {
        None
    }
}

fn save_windows(
    recorder: &mut Recorder,
    t: i64,
    stop: Option<&Stop>,
    out: &Path,
    identity: Option<u64>,
    requested: [i64; 2],
    saved: &mut Vec<u64>,
) -> Result<(), (u8, String)> {
    let mut save_errors = Vec::new();
    let mut windows = std::collections::VecDeque::from(recorder.take(t, stop.is_some()));
    while let Some(w) = windows.pop_front() {
        // The session may stop after this window's inclusive endpoint.
        let reason = if t > w.mark + requested[1] {
            Stop::Complete
        } else if matches!(stop, Some(Stop::Disconnected)) {
            Stop::Disconnected
        } else {
            Stop::Interrupted
        };
        let mark = w.id;
        if let Err(err) = save(out, w, identity, requested, reason) {
            // The first failure ends monitoring. Flush pending marks at the
            // last observation, before returning the original save error.
            if save_errors.is_empty() && stop.is_none() {
                windows.extend(recorder.take(t, true));
            }
            save_errors.push(format!("Could not save mark {mark} ({err})"));
            continue;
        }
        saved.push(mark);
        crate::diagnostic(format_args!("Saved mark {mark}"));
    }
    if !save_errors.is_empty() {
        return Err(failed(format!(
            "{}; saved marks {saved:?}",
            save_errors.join(". ")
        )));
    }
    Ok(())
}

fn handle_mark(
    recorder: &mut Recorder,
    t: i64,
    out: &Path,
    identity: Option<u64>,
    requested: [i64; 2],
    saved: &mut Vec<u64>,
) -> Result<MarkReply, (u8, String)> {
    // A window can finish while the socket request is being read. Use the
    // same timestamp for the inclusive cutoff and the new mark.
    save_windows(recorder, t, None, out, identity, requested, saved)?;
    Ok(match recorder.mark(t) {
        Ok(id) => MarkReply::Accepted {
            mark_id: id,
            requested_ns: requested,
        },
        Err(reason) => MarkReply::Rejected {
            error: reason.to_owned(),
        },
    })
}

fn send_mark_reply(
    mut stream: impl Write,
    result: Result<MarkReply, (u8, String)>,
) -> Result<(), (u8, String)> {
    // Saving expired windows failed before recorder.mark could accept this request.
    // Keep the detailed save error on the monitor side.
    let (response, outcome) = match result {
        Ok(reply) => (reply, Ok(())),
        Err(error) => (
            MarkReply::Rejected {
                error: "Mark rejected. The monitor could not save an earlier mark. Check the naberius diagnose output before starting a new session.".to_owned(),
            },
            Err(error),
        ),
    };
    // Serialize the small reply first to avoid a socket write per JSON token.
    if let Ok(bytes) = serde_json::to_vec(&response) {
        let _ = stream.write_all(&bytes);
    }
    outcome
}

type CpuCounters = [u64; 8];

fn cpu_permille(previous: CpuCounters, current: CpuCounters) -> Option<u16> {
    // Subtract before summing so growth in one counter cannot hide a decrease in another.
    let mut delta = 0u64;
    let mut busy = 0u64;
    for (index, (old, new)) in previous.into_iter().zip(current).enumerate() {
        let ticks = new.checked_sub(old)?;
        delta = delta.checked_add(ticks)?;
        // Exclude idle and iowait from busy time.
        if !matches!(index, 3 | 4) {
            busy += ticks;
        }
    }
    let permille = (u128::from(busy) * 1000).checked_div(u128::from(delta))?;
    Some(permille as u16)
}

fn cpu_counters(mut stat: impl BufRead) -> Option<CpuCounters> {
    let mut aggregate = String::new();
    stat.read_line(&mut aggregate).ok()?;
    let mut fields = aggregate.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    // Guest time is already included in the first eight counters.
    let mut cpu = [0u64; 8];
    for counter in &mut cpu {
        *counter = fields.next()?.parse().ok()?;
    }
    cpu.iter().try_fold(0u64, |sum, n| sum.checked_add(*n))?;
    Some(cpu)
}

fn used_memory(mut input: impl BufRead) -> Option<u64> {
    let kb = |text: &str| {
        let mut fields = text.split_whitespace();
        let value = fields.next()?.parse::<u64>().ok()?;
        (fields.next()? == "kB" && fields.next().is_none()).then_some(value)
    };
    let (mut total, mut available) = (None, None);
    let mut line = String::new();
    while input.read_line(&mut line).ok()? != 0 {
        if total.is_none()
            && let Some(value) = line.strip_prefix("MemTotal:")
        {
            let capacity = kb(value)?;
            if capacity == 0 {
                return None;
            }
            total = Some(capacity);
        } else if available.is_none()
            && let Some(value) = line.strip_prefix("MemAvailable:")
        {
            available = Some(kb(value)?);
        }
        if let (Some(total), Some(available)) = (total, available) {
            return total.checked_sub(available)?.checked_mul(1024);
        }
        line.clear();
    }
    None
}

fn read_cpu() -> Option<CpuCounters> {
    // Keep read-ahead small even on hosts with many per-CPU rows.
    let stat = fs::File::open("/proc/stat").ok()?;
    cpu_counters(BufReader::with_capacity(256, stat))
}

fn load_sample(
    t: i64,
    interval: i64,
    previous: &mut Option<CpuCounters>,
    current: Option<CpuCounters>,
    memory: Option<u64>,
) -> Record {
    let mut row = Record::new(t, Kind::Load, Op::Sample, 0);
    row.interval_ns = Some(interval);
    row.memory_bytes = memory;
    if let (Some(old), Some(new)) = (*previous, current) {
        row.cpu_permille = cpu_permille(old, new);
    }
    *previous = current;
    row
}

enum BatchError {
    Read(io::ErrorKind),
    Invalid { line: usize, column: usize },
    Incomplete { line: usize },
}

impl BatchError {
    fn describe(&self, what: &str) -> String {
        match self {
            Self::Read(kind) => format!("Could not read the {what} from pw-dump ({kind})"),
            Self::Invalid { line, column } => {
                format!("Invalid {what} from pw-dump at line {line}, column {column}")
            }
            Self::Incomplete { line } => format!("Incomplete {what} from pw-dump at line {line}"),
        }
    }
}

enum Batch {
    Items(Vec<Value>),
    Error(BatchError),
}

fn read_batches(reader: impl Read, tx: mpsc::SyncSender<Batch>, overflow: &AtomicBool) {
    for batch in serde_json::Deserializer::from_reader(reader).into_iter::<Vec<Value>>() {
        let items = match batch {
            Ok(items) => items,
            Err(err) => {
                // Serde messages can quote private PipeWire values.
                let line = err.line();
                let problem = if let Some(kind) = err.io_error_kind() {
                    BatchError::Read(kind)
                } else if err.is_eof() {
                    BatchError::Incomplete { line }
                } else {
                    BatchError::Invalid {
                        line,
                        column: err.column(),
                    }
                };
                let _ = tx.send(Batch::Error(problem));
                break;
            }
        };
        if items.is_empty() {
            continue;
        }
        match tx.try_send(Batch::Items(items)) {
            Ok(()) => (),
            Err(mpsc::TrySendError::Full(_)) => {
                overflow.store(true, Relaxed);
                break;
            }
            Err(_) => break,
        }
    }
}

fn initial_graph(
    rx: &mpsc::Receiver<Batch>,
    interrupted: &AtomicBool,
    overflow: &AtomicBool,
) -> Result<Graph, (u8, String)> {
    let mut saw_entries = false;
    let mut graph = Graph::default();
    let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| precondition("Timed out waiting for the initial PipeWire snapshot. Run naberius doctor to check the connection."))?;
        // Check Ctrl+C even when the subscription is silent during startup.
        let received = rx.recv_timeout(remaining.min(Duration::from_millis(50)));
        if interrupted.load(Relaxed) {
            return Err((130, "interrupted before initial snapshot".into()));
        }
        let batch = match received {
            Ok(Batch::Items(batch)) => batch,
            Ok(Batch::Error(err)) => {
                return Err(precondition(format!(
                    "{}. Run naberius doctor to check the connection.",
                    err.describe("initial snapshot")
                )));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let missing = if saw_entries {
                    "no usable registry entries"
                } else {
                    "no registry entries"
                };
                return Err(precondition(format!(
                    "The pw-dump stream ended with {missing} for the initial snapshot. Run naberius doctor to check the connection."
                )));
            }
        };
        // read_batches skips empty arrays. Removal-only batches cannot establish state.
        saw_entries = true;
        let ready = graph.update(batch);
        if overflow.load(Relaxed) {
            return Err(precondition(
                "The PipeWire notification queue filled during startup. Please retry when there are fewer audio changes.",
            ));
        }
        if ready {
            return Ok(graph);
        }
    }
}

pub fn diagnose(
    target: String,
    before: u8,
    after: u8,
    out: PathBuf,
    details: &mut crate::inspector::Details,
) -> crate::Outcome {
    let requested = [-i64::from(before) * SECOND, i64::from(after) * SECOND];
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal = interrupted.clone();
    ctrlc::set_handler(move || signal.store(true, Relaxed)).map_err(failed)?;
    let mut child = Monitor(
        pw_dump_command()
            .args(["-m", "-N"])
            // Let diagnose handle terminal Ctrl+C and reap pw-dump after saving windows.
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(pw_dump_error)?,
    );
    let reader = BufReader::new(child.0.stdout.take().unwrap());
    let (tx, rx) = mpsc::sync_channel(32);
    let overflow = Arc::new(AtomicBool::new(false));
    let reader_overflow = overflow.clone();
    spawn_dump_reader(move || read_batches(reader, tx, &reader_overflow))?;
    let mut graph = initial_graph(&rx, &interrupted, &overflow)?;
    let Some(id) = graph.unique_target(&target) else {
        return Err(target_error(details, graph.doctor(Some(&target))));
    };
    let identity = graph.identity(id);
    let mut recorder = Recorder::new(0, -requested[0], requested[1]);
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as i64;
    for event in graph.changes(id, 0, true) {
        recorder.push(event);
    }
    let session = std::process::id();
    let path = session_directory(true)
        .map_err(failed)?
        .join(format!("{session}.sock"));
    let socket = Session::bind(path).map_err(failed)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&out)
        .map_err(|err| match err.kind() {
            _ if err.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                failed("Could not create the output directory because the path follows too many symbolic links. Use --out to specify a new directory under a directly accessible parent (e.g. --out ./cuts).")
            }
            io::ErrorKind::AlreadyExists => {
                failed("The output already exists. Choose a new directory with --out.")
            }
            io::ErrorKind::NotFound => {
                failed("Could not create the output directory. Choose a new path with --out under an existing parent directory.")
            }
            io::ErrorKind::NotADirectory => {
                failed("The output path uses a file as a parent directory. Choose a new directory with --out under an existing directory.")
            }
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                failed(format!("Could not create the output directory ({err}). Choose a new path with --out under a writable parent directory."))
            }
            _ if path_too_long(&err) => {
                failed("The output directory path is too long. Choose a shorter path with --out.")
            }
            _ => failed(err),
        })?;
    crate::diagnostic(format_args!("Ready, session {session}"));
    crate::diagnostic(format_args!(
        "Run this command in another terminal when you notice a dropout.\nnaberius mark --event dropout --session {session}"
    ));
    // Distinguish a session with no saved marks from a failure before readiness.
    let saved = details.saved_mark_ids.insert(Vec::new());
    let mut previous = read_cpu();
    let mut sampled = now();
    loop {
        let mut loss = None;
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(Batch::Items(batch)) => {
                let t = now();
                graph.update(batch);
                if graph.identity(id) != identity {
                    loss = Some(MonitorLoss::Target);
                }
                for event in graph.changes(loss.is_none().then_some(id), t, false) {
                    recorder.push(event);
                }
            }
            Ok(Batch::Error(err)) => loss = Some(MonitorLoss::UpdateError(err)),
            Err(mpsc::RecvTimeoutError::Disconnected) => loss = Some(MonitorLoss::Subscription),
            Err(_) => (),
        }
        let t = now();
        if overflow.load(Relaxed) && !matches!(loss, Some(MonitorLoss::Target)) {
            loss = Some(MonitorLoss::Overflow);
        }
        if let Some(reason) = &loss {
            recorder.push(reason.gap(t));
        }
        if t - sampled >= SECOND {
            let current = read_cpu();
            let memory = fs::File::open("/proc/meminfo")
                .ok()
                .and_then(|file| used_memory(BufReader::with_capacity(256, file)));
            let r = load_sample(t, t - sampled, &mut previous, current, memory);
            sampled = t;
            recorder.push(r);
        }
        let stop = monitor_stop(loss, interrupted.load(Relaxed));
        save_windows(
            &mut recorder,
            t,
            stop.as_ref().map(|(reason, _, _)| reason),
            &out,
            identity,
            requested,
            saved,
        )
        .map_err(|(code, cause)| match &stop {
            Some((_, _, message)) => (code, format!("{message}. {cause}")),
            None => (code, cause),
        })?;
        if let Some((reason, code, message)) = stop {
            if matches!(reason, Stop::Interrupted) && saved.is_empty() {
                crate::diagnostic(format_args!(
                    "No marks were saved. The in-memory history was discarded."
                ));
            }
            return Err((code, format!("{message}; saved marks {saved:?}")));
        }
        let stream = match socket.accept_mark_client() {
            Ok(Some(stream)) => stream,
            Ok(None) => continue,
            Err(message) => {
                // Release the listener before trying to save with limited descriptors.
                drop(socket);
                return match save_windows(
                    &mut recorder,
                    t,
                    Some(&Stop::Interrupted),
                    &out,
                    identity,
                    requested,
                    saved,
                ) {
                    Ok(()) => Err(failed(format!("{message}; saved marks {saved:?}"))),
                    Err((_, cause)) => Err(failed(format!("{message}. {cause}"))),
                };
            }
        };
        let deadline = Instant::now() + Duration::from_millis(100);
        if !read_mark_request(&stream, deadline).unwrap_or(false) {
            continue;
        }
        let result = handle_mark(&mut recorder, now(), &out, identity, requested, saved);
        send_mark_reply(stream, result)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_applies_every_entry_in_order_and_rejects_trailing_data() {
        let input = br#"[
            {"id":1,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":41}}},
            {"id":2,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":42}}},
            {"id":1,"info":null}
        ]"#;
        let graph = parse_snapshot(input).unwrap().unwrap();
        assert_eq!(graph.unique_target("serial:41"), None);
        assert_eq!(graph.unique_target("serial:42"), Some(2));
        assert!(parse_snapshot(&[input.as_slice(), b" []"].concat()).is_err());
        assert!(parse_snapshot(&input[..input.len() - 1]).is_err());
    }

    #[test]
    fn monitor_exit_matches_the_reason_used_for_pending_windows() {
        assert!(monitor_stop(None, false).is_none());
        assert!(matches!(
            monitor_stop(None, true),
            Some((Stop::Interrupted, 130, message)) if message == "interrupted"
        ));
        for interrupted in [false, true] {
            for (loss, hint, op) in [
                (MonitorLoss::Target, "target", Op::Lost),
                (MonitorLoss::Subscription, "pw-dump", Op::Lost),
                (
                    MonitorLoss::UpdateError(BatchError::Invalid { line: 8, column: 3 }),
                    "line 8, column 3",
                    Op::Lost,
                ),
                (
                    MonitorLoss::UpdateError(BatchError::Read(io::ErrorKind::BrokenPipe)),
                    "Could not read the update from pw-dump",
                    Op::Lost,
                ),
                (MonitorLoss::Overflow, "queue", Op::Overflow),
            ] {
                assert_eq!(loss.gap(42), Record::new(42, Kind::Gap, op, 0));
                assert!(matches!(
                    monitor_stop(Some(loss), interrupted),
                    Some((Stop::Disconnected, 1, message)) if message.contains(hint)
                ));
            }
        }
    }

    #[test]
    fn closed_session_before_request_cannot_accept_a_mark() {
        let (client, server) = UnixStream::pair().unwrap();
        drop(server);
        let (code, message) = request_mark(client).unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("No mark was sent"), "{message}");
        assert!(message.contains("naberius diagnose"));
        assert!(!message.contains("may have been accepted"));
    }

    #[test]
    fn closed_session_after_request_leaves_acceptance_unconfirmed() {
        let (client, server) = UnixStream::pair().unwrap();
        let monitor = thread::spawn(move || {
            assert!(read_mark_request(&server, Instant::now() + Duration::from_secs(1)).unwrap());
        });
        let result = request_mark(client);
        monitor.join().unwrap();
        let (code, message) = result.unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("may have been accepted"), "{message}");
        assert!(message.contains("Saved mark"));
        assert!(!message.contains("No mark was sent"));
    }

    #[test]
    fn mark_request_timeout_covers_the_whole_message() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_millis(100);
        let writer = thread::spawn(move || {
            for byte in REQUEST {
                if client.write_all(&[*byte]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });
        let result = read_mark_request(&server, deadline);
        drop(server);
        writer.join().unwrap();
        assert!(!result.unwrap_or(false));
    }

    #[test]
    fn mark_request_requires_the_exact_message_and_eof() {
        for message in [REQUEST, b"", b"1 dropout", b"1 dropout\nX", b"2 dropout\n"] {
            let (mut client, server) = UnixStream::pair().unwrap();
            for chunk in message.chunks(3) {
                client.write_all(chunk).unwrap();
            }
            client.shutdown(std::net::Shutdown::Write).unwrap();
            assert_eq!(
                read_mark_request(&server, Instant::now() + Duration::from_secs(1)).unwrap(),
                message == REQUEST
            );
        }
    }

    #[test]
    fn mark_request_can_outlast_the_oldest_open_window() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = Recorder::new(0, SECOND, SECOND);
        for t in 0..4 {
            recorder.mark(t).unwrap();
        }
        let mut saved = Vec::new();
        let mut request = |t| {
            handle_mark(
                &mut recorder,
                t,
                dir.path(),
                None,
                [-SECOND, SECOND],
                &mut saved,
            )
            .unwrap()
        };
        assert!(matches!(request(SECOND), MarkReply::Rejected { .. }));
        assert!(matches!(
            request(SECOND + 1),
            MarkReply::Accepted { mark_id: 5, .. }
        ));
        assert_eq!(saved, [1]);
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.path().join("1/manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["stop"], "complete");
        let pending = recorder.take(SECOND + 2, true);
        assert_eq!(pending.len(), 4);
        assert_eq!(pending.last().unwrap().mark, SECOND + 1);
    }

    #[test]
    fn exported_full_window_keeps_the_mark_and_counts_loss_on_both_sides() {
        use crate::recorder::LIMIT;

        let dir = tempfile::tempdir().unwrap();
        let mut recorder = Recorder::new(0, SECOND, SECOND);
        for t in 0..=LIMIT {
            recorder.push(Record::new(t as i64, Kind::Node, Op::Change, 1));
        }
        recorder.mark(SECOND).unwrap();
        for t in [SECOND + 1, SECOND + 2] {
            recorder.push(Record::new(t, Kind::Node, Op::Change, 1));
        }
        save_windows(
            &mut recorder,
            2 * SECOND + 1,
            None,
            dir.path(),
            Some(1),
            [-SECOND, SECOND],
            &mut Vec::new(),
        )
        .unwrap();

        let path = dir.path().join("report.zip");
        crate::report::run(&dir.path().join("1"), Some(&path)).unwrap();
        let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        let mut read = |name| {
            let mut text = String::new();
            archive
                .by_name(name)
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            text
        };
        // Four early rows make room for the leading gap, the mark and its successor.
        // The second post-mark update displaces the first, leaving a trailing gap.
        let manifest: Value = serde_json::from_str(&read("manifest.json")).unwrap();
        assert_eq!(manifest["gaps"], 2);
        assert_eq!(manifest["stop"], "complete");
        assert_eq!(manifest["actual_ns"], json!([4 - SECOND, 1]));
        let timeline = read("timeline.csv");
        let mut rows = timeline.lines();
        rows.next().unwrap(); // CSV header
        assert_eq!(rows.next(), Some("-999.999996,gap,,,,overflow,4,,,,,"));
        assert_eq!(rows.next_back(), Some("0.000001,gap,,,,overflow,2,,,,,"));
        assert_eq!(rows.next_back(), Some("0.000000,mark,,,,dropout,,,,,,"));
        assert_eq!(rows.count(), LIMIT - 3);
        let report = read("report.md");
        assert!(report.contains("The total number of lost events is 6."));
        assert!(report.contains("Partial window."));
    }

    #[test]
    fn capture_write_errors_preserve_the_file_name_and_error_kind_only() {
        let dir = tempfile::tempdir().unwrap();
        let error = write_capture_file(dir.path(), "manifest.json", |file| {
            file.write_all(b"{")?;
            Err(io::ErrorKind::StorageFull.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let message = error.to_string();
        assert!(message.contains("manifest.json"), "{message}");
        assert!(!message.contains(dir.path().to_str().unwrap()), "{message}");
    }

    #[test]
    fn saved_gap_count_tracks_rows_even_when_loss_counts_are_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = Recorder::new(0, SECOND, SECOND);
        let mut gap = Record::new(0, Kind::Gap, Op::Overflow, 0);
        gap.lost = Some(7);
        recorder.push(gap);
        recorder.mark(SECOND).unwrap();
        recorder.push(Record::new(2 * SECOND, Kind::Gap, Op::Lost, 0));
        let window = recorder.take(2 * SECOND + 1, false).pop().unwrap();
        save(dir.path(), window, None, [-SECOND, SECOND], Stop::Complete).unwrap();

        let preview = crate::report::run(&dir.path().join("1"), None).unwrap();
        let files = &preview["files"];
        let manifest: Value =
            serde_json::from_str(files["manifest.json"].as_str().unwrap()).unwrap();
        assert_eq!(manifest["gaps"], 2);
        assert!(
            files["report.md"]
                .as_str()
                .unwrap()
                .contains("lost events is unknown")
        );
    }

    #[test]
    fn disconnect_at_one_window_endpoint_leaves_the_previous_window_complete() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = Recorder::new(0, SECOND, SECOND);
        recorder.mark(SECOND).unwrap();
        recorder.mark(SECOND + 1).unwrap();
        // The first window ended one nanosecond before the subscription was lost.
        let t = 2 * SECOND + 1;
        recorder.push(MonitorLoss::Subscription.gap(t));
        let mut saved = Vec::new();
        save_windows(
            &mut recorder,
            t,
            Some(&Stop::Disconnected),
            dir.path(),
            None,
            [-SECOND, SECOND],
            &mut saved,
        )
        .unwrap();
        assert_eq!(saved, [1, 2]);

        for (id, stop, gaps) in [("1", "complete", 0), ("2", "disconnected", 1)] {
            let preview = crate::report::run(&dir.path().join(id), None).unwrap();
            let files = &preview["files"];
            let manifest: Value =
                serde_json::from_str(files["manifest.json"].as_str().unwrap()).unwrap();
            assert_eq!(manifest["actual_ns"], json!([-SECOND, SECOND]));
            assert_eq!(manifest["stop"], stop);
            assert_eq!(manifest["gaps"], gaps);
            let timeline = files["timeline.csv"].as_str().unwrap();
            assert_eq!(timeline.contains("1000.000000,gap,,,,lost,"), gaps == 1);
        }
    }

    #[test]
    fn replaced_output_symlink_does_not_redirect_a_mark() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("PRIVATE");
        let elsewhere = tempfile::tempdir().unwrap();
        fs::create_dir(&out).unwrap();
        let mut recorder = Recorder::new(0, SECOND, 0);
        recorder.mark(0).unwrap();
        fs::remove_dir(&out).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &out).unwrap();

        let mut saved = vec![];
        let (code, error) = save_windows(
            &mut recorder,
            1,
            None,
            &out.join("."),
            None,
            [-SECOND, 0],
            &mut saved,
        )
        .unwrap_err();
        assert_eq!(code, 1);
        assert!(
            error.contains("--out") && error.contains("symbolic link"),
            "{error}"
        );
        assert!(!error.contains("PRIVATE"), "{error}");
        assert!(saved.is_empty());
        assert!(fs::read_dir(elsewhere.path()).unwrap().next().is_none());
    }

    #[test]
    fn missing_output_directory_does_not_expose_the_mark_staging_path() {
        let dir = tempfile::tempdir().unwrap();
        let sentinel = dir.path().join("PRIVATE-FILE");
        fs::write(&sentinel, "sentinel").unwrap();
        for (out, problem) in [
            (
                dir.path().join("PRIVATE"),
                "the --out directory no longer exists",
            ),
            (
                sentinel.join("cuts"),
                "part of the --out path is no longer a directory",
            ),
        ] {
            let mut recorder = Recorder::new(0, SECOND, SECOND);
            recorder.mark(0).unwrap();
            let mut saved = vec![];
            let (code, error) = save_windows(
                &mut recorder,
                SECOND + 1,
                None,
                &out,
                None,
                [-SECOND, SECOND],
                &mut saved,
            )
            .unwrap_err();
            assert_eq!(code, 1);
            assert!(error.contains("Could not save mark 1"), "{error}");
            assert!(error.contains(problem), "{error}");
            assert!(
                error.contains("Restart naberius diagnose with a new output directory"),
                "{error}"
            );
            assert!(!error.contains("PRIVATE"), "{error}");
            assert!(saved.is_empty());
            assert!(!out.exists());
        }
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel");
    }

    #[test]
    fn occupied_mark_paths_preserve_directories_and_dangling_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        let missing = out.join("PRIVATE");
        fs::create_dir(out.join("1")).unwrap();
        std::os::unix::fs::symlink(&missing, out.join("2")).unwrap();
        let mut recorder = Recorder::new(0, SECOND, 0);
        recorder.mark(0).unwrap();
        recorder.mark(1).unwrap();
        let windows = recorder.take(2, false);
        assert_eq!(windows.len(), 2);
        for window in windows {
            let err = save(out, window, None, [-SECOND, 0], Stop::Complete).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            assert!(!err.to_string().contains("PRIVATE"));
        }
        assert!(fs::read_dir(out.join("1")).unwrap().next().is_none());
        assert_eq!(fs::read_link(out.join("2")).unwrap(), missing);
        assert!(!missing.exists());
    }

    #[test]
    fn save_conflict_flushes_later_windows_at_the_last_observation() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        fs::write(out.join("1"), "existing").unwrap();
        let mut recorder = Recorder::new(0, SECOND, SECOND);
        recorder.mark(0).unwrap();
        recorder.mark(SECOND / 2).unwrap();
        let mut saved = vec![];
        let result = handle_mark(
            &mut recorder,
            SECOND + 1,
            out,
            None,
            [-SECOND, SECOND],
            &mut saved,
        );
        let mut reply = Vec::new();
        let (code, error) = send_mark_reply(&mut reply, result).unwrap_err();
        let (status, message) = read_mark_reply(reply.as_slice()).unwrap_err();
        assert_eq!(status, 4, "{message}");
        assert!(message.contains("Mark rejected"));
        assert!(message.contains("earlier mark"));
        assert!(!message.contains(out.to_str().unwrap()));
        assert!(recorder.take(SECOND + 2, true).is_empty());
        assert_eq!(code, 1);
        assert!(error.contains("Could not save mark 1"));
        assert!(error.contains("already exists"), "{error}");
        assert!(error.contains("left untouched"), "{error}");
        assert!(error.contains("new --out directory"), "{error}");
        assert!(!error.contains(out.to_str().unwrap()), "{error}");
        assert_eq!(fs::read_to_string(out.join("1")).unwrap(), "existing");
        assert_eq!(saved, [2]);
        assert!(error.contains("saved marks [2]"));
        let manifest: Value =
            serde_json::from_slice(&fs::read(out.join("2/manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["stop"], "interrupted");
        assert_eq!(manifest["actual_ns"][1], SECOND / 2 + 1);
        assert!(out.join("2/events.jsonl").is_file());
    }

    #[test]
    fn empty_batches_leave_queue_capacity_for_removals() {
        let (tx, rx) = mpsc::sync_channel(1);
        let overflow = AtomicBool::new(false);
        let input = br#"[] [] [{"id":8,"info":null}] []"#;
        read_batches(input.as_slice(), tx, &overflow);
        assert!(!overflow.load(Relaxed));
        let Batch::Items(items) = rx.recv().unwrap() else {
            panic!("expected a removal")
        };
        assert_eq!(items, vec![json!({"id":8,"info":null})]);
        assert!(rx.recv().is_err());
    }

    struct FailedRead;
    impl Read for FailedRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "PRIVATE"))
        }
    }

    #[test]
    fn doctor_read_errors_retain_only_the_error_kind() {
        let (code, message) = read_doctor_snapshot(b"[]".as_slice().chain(FailedRead)).unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("snapshot from pw-dump"), "{message}");
        assert!(message.contains(&io::ErrorKind::ConnectionReset.to_string()));
        assert!(message.contains("pw-dump -N"));
        assert!(!message.contains("PRIVATE"));
    }

    #[test]
    fn subscription_read_errors_retain_only_the_error_kind() {
        let (tx, rx) = mpsc::sync_channel(1);
        let overflow = AtomicBool::new(false);
        read_batches(b"[".as_slice().chain(FailedRead), tx, &overflow);
        let Err((code, message)) = initial_graph(&rx, &AtomicBool::new(false), &overflow) else {
            panic!("accepted an unreadable snapshot");
        };
        assert_eq!(code, 4);
        assert!(message.contains("initial snapshot from pw-dump"));
        assert!(
            message.contains(&io::ErrorKind::ConnectionReset.to_string()),
            "{message}"
        );
        assert!(!message.contains("PRIVATE"));
    }

    #[test]
    fn startup_rejects_a_usable_snapshot_if_the_next_update_was_dropped() {
        let (tx, rx) = mpsc::sync_channel(1);
        let overflow = AtomicBool::new(false);
        let input =
            br#"[{"id":8,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":41}}}]
                        [{"id":8,"info":null}]"#;
        read_batches(input.as_slice(), tx, &overflow);
        let Err((code, message)) = initial_graph(&rx, &AtomicBool::new(false), &overflow) else {
            panic!("accepted stale registry state");
        };
        assert_eq!(code, 4);
        assert!(
            message.contains("queue") && message.contains("retry"),
            "{message}"
        );
    }

    #[test]
    fn nonempty_batches_still_signal_queue_overflow() {
        let (tx, rx) = mpsc::sync_channel(1);
        let overflow = AtomicBool::new(false);
        let input = br#"[{"id":8,"info":null}] [] [{"id":9,"info":null}]"#;
        read_batches(input.as_slice(), tx, &overflow);
        assert!(overflow.load(Relaxed));
        let Batch::Items(items) = rx.recv().unwrap() else {
            panic!("expected a removal")
        };
        assert_eq!(items, vec![json!({"id":8,"info":null})]);
    }

    #[test]
    fn mark_requires_an_acknowledgment_with_an_id_and_window() {
        let minimum = r#"{"mark_id":1,"requested_ns":[-1000000000,0]}"#;
        let maximum = r#"{"mark_id":1,"requested_ns":[-120000000000,60000000000]}"#;
        for accepted in [minimum, maximum, &format!("{minimum:1024}")] {
            assert_eq!(
                read_mark_reply(accepted.as_bytes()).unwrap(),
                serde_json::from_str::<Value>(accepted).unwrap()
            );
        }
        assert_eq!(
            read_mark_reply(br#"{"error":"four windows already open"}"#.as_slice()),
            Err(precondition("four windows already open"))
        );

        for reply in [
            "{}",
            r#"{"mark_id":1}"#,
            r#"{"mark_id":0,"requested_ns":[-1000000000,0]}"#,
            r#"{"mark_id":1,"requested_ns":[0,-1]}"#,
            r#"{"mark_id":1,"requested_ns":[-999999999,0]}"#,
            r#"{"mark_id":1,"requested_ns":[-120000000001,0]}"#,
            r#"{"mark_id":1,"requested_ns":[-1000000000,60000000001]}"#,
            r#"{"mark_id":1,"requested_ns":[-1000000000,0],"error":"conflict"}"#,
        ] {
            assert_eq!(
                read_mark_reply(reply.as_bytes()).unwrap_err().0,
                1,
                "{reply}"
            );
        }

        let rejection = json!({"error": format!("PRIVATE {}", "x".repeat(1024))}).to_string();
        for reply in [format!("{minimum:1025}"), rejection] {
            let (code, message) = read_mark_reply(reply.as_bytes()).unwrap_err();
            assert_eq!(code, 1);
            assert!(message.starts_with("The mark reply exceeds the 1024-byte limit."));
            assert!(message.contains("Saved mark"));
            assert!(message.contains("may have been accepted"));
            assert!(!message.contains("PRIVATE"));
        }
    }

    #[test]
    fn ambiguous_mark_replies_cannot_confirm_acceptance_or_rejection() {
        for reply in [
            r#"[1,[-1000000000,0]]"#,
            r#"["PRIVATE"]"#,
            r#"{"mark_id":1,"mark_id":2,"requested_ns":[-1000000000,0]}"#,
            r#"{"mark_id":1,"requested_ns":[-1000000000,0],"requested_ns":[-2000000000,0]}"#,
            r#"{"error":"PRIVATE","error":"conflicting reason"}"#,
            r#"{"error":"PRIVATE","mark_id":1}"#,
        ] {
            let (code, message) = read_mark_reply(reply.as_bytes()).unwrap_err();
            assert_eq!(code, 1);
            assert!(message.contains("may have been accepted"));
            assert!(message.contains("Saved mark"));
            assert!(!message.contains("PRIVATE"));
        }
    }

    #[test]
    fn invalid_rejection_reasons_do_not_reach_the_terminal() {
        for reason in ["マークを受け付けられませんでした", "تعذر تسجيل العلامة"]
        {
            let reply = json!({"error":reason}).to_string();
            assert_eq!(read_mark_reply(reply.as_bytes()), Err(precondition(reason)));
        }

        for reason in [
            "",
            "   ",
            "bad\nreply",
            "\u{1b}[31mSECRET",
            "bad\u{2028}SECRET",
            "bad\u{2029}SECRET",
            "\u{202e}SECRET",
            "\u{2066}SECRET\u{2069}",
            "\u{200f}SECRET",
            "\u{061c}SECRET",
        ] {
            let reply = json!({"error":reason}).to_string();
            let (code, message) = read_mark_reply(reply.as_bytes()).unwrap_err();
            assert_eq!(code, 1);
            assert!(message.contains("Invalid mark reply"));
            assert!(message.contains("before retrying"));
            assert!(!message.contains("SECRET"));
        }
    }

    #[test]
    fn partial_mark_replies_do_not_restart_the_timeout() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let reader = MarkReplyReader {
            stream: reader,
            deadline: Instant::now() + Duration::from_millis(100),
        };
        let sender = thread::spawn(move || {
            for chunk in br#"{"mark_id":1,"requested_ns":[-1000000000,0]}"#.chunks(5) {
                if writer.write_all(chunk).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });
        let result = read_mark_reply(reader);
        sender.join().unwrap();
        let (code, message) = result.unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("Timed out"), "{message}");
        assert!(message.contains("Saved mark"));
    }

    #[test]
    fn missing_mark_confirmation_warns_before_retrying() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let (code, message) = read_mark_reply(&reader).unwrap_err();
        assert_eq!(code, 1);
        assert!(
            message.starts_with("Timed out waiting for the mark reply."),
            "{message}"
        );
        assert!(message.contains("Saved mark"));
        assert!(message.contains("separate mark with a new timestamp"));

        writer.write_all(br#"{"error":"PRIVATE"#).unwrap();
        let (code, message) = read_mark_reply(&reader).unwrap_err();
        assert_eq!(code, 1);
        assert!(
            message.starts_with("Timed out waiting for the mark reply to finish."),
            "{message}"
        );
        assert!(!message.contains("PRIVATE"), "{message}");
        assert!(message.contains("Saved mark"));
        assert!(message.contains("separate mark with a new timestamp"));

        writer.write_all(br#"{"mark_id":1"#).unwrap();
        writer.shutdown(std::net::Shutdown::Write).unwrap();
        let (code, message) = read_mark_reply(reader).unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("Incomplete mark reply"));
        assert!(message.contains("Saved mark"));
        assert!(message.contains("separate mark with a new timestamp"));
    }

    #[test]
    fn cpu_sampling_stops_after_the_aggregate_row() {
        let mut stat = b"cpu 50 0 0 45 5 0 0 1 10 0\ncpu0 20 0 0 20 0 0 0 0\n".as_slice();
        assert_eq!(cpu_counters(&mut stat), Some([50, 0, 0, 45, 5, 0, 0, 1]));
        assert_eq!(stat, b"cpu0 20 0 0 20 0 0 0 0\n");
        let incomplete = b"cpu 50 0 0 45 5\n0 0 1\n";
        assert_eq!(cpu_counters(incomplete.as_slice()), None);
    }

    #[test]
    fn memory_sampling_stops_after_both_counters_in_either_order() {
        for input in [
            "MemTotal: 100 kB\nMemFree: 20 kB\nMemAvailable: 60 kB\nBuffers: 5 kB\n",
            "MemAvailable: 60 kB\nMemFree: 20 kB\nMemTotal: 100 kB\nBuffers: 5 kB\n",
        ] {
            let mut mem = input.as_bytes();
            assert_eq!(used_memory(&mut mem), Some(40960));
            assert_eq!(mem, b"Buffers: 5 kB\n");
        }
        assert_eq!(used_memory(b"MemTotal: 100 kB".as_slice()), None);
    }

    #[test]
    fn host_readings_require_aggregate_cpu_and_known_memory_units() {
        assert_eq!(cpu_counters("cpu0 50 0 0 50 0 0 0 0".as_bytes()), None);
        assert_eq!(cpu_counters("cpu 50 0 0 50 0".as_bytes()), None);
        assert_eq!(
            cpu_counters("cpu  50 0 0 45 5 0 0 1 10 0".as_bytes()),
            Some([50, 0, 0, 45, 5, 0, 0, 1])
        );
        for input in [
            "MemTotal: 100 MB\nMemAvailable: 60 kB",
            "MemTotal: 100 kB\nMemAvailable: 60",
            "MemTotal: 100 kB 200 kB\nMemAvailable: 60 kB",
            "MemTotal: 100 kB\nMemAvailable: 60 kB unexpected",
        ] {
            assert_eq!(used_memory(input.as_bytes()), None, "{input}");
        }
        assert_eq!(
            used_memory(b"MemTotal: 100 kB  \nMemAvailable: 60 kB\t".as_slice()),
            Some(40960)
        );
    }

    #[test]
    fn zero_memory_capacity_is_unknown_but_zero_usage_is_valid() {
        for (total, available, expected) in
            [(0, 0, None), (100, 100, Some(0)), (100, 0, Some(102400))]
        {
            let input = format!("MemTotal: {total} kB\nMemAvailable: {available} kB\n");
            assert_eq!(used_memory(input.as_bytes()), expected, "{input}");
        }
    }

    #[test]
    fn host_counters_accept_the_largest_totals_and_reject_overflow() {
        let cpu = |extra| {
            let stat = format!("cpu {} 0 0 0 0 0 0 {extra}", u64::MAX - 1);
            cpu_counters(stat.as_bytes())
        };
        assert_eq!(cpu(1), Some([u64::MAX - 1, 0, 0, 0, 0, 0, 0, 1]));
        assert_eq!(cpu(2), None);

        let max_kb = u64::MAX / 1024;
        let memory = |available| {
            let mem = format!(
                "MemTotal: {} kB\nMemAvailable: {available} kB\n",
                max_kb + 1
            );
            used_memory(mem.as_bytes())
        };
        assert_eq!(memory(1), Some(max_kb * 1024));
        assert_eq!(memory(0), None);
    }

    #[test]
    fn missing_host_readings_only_affect_dependent_values() {
        let memory = used_memory("MemTotal: 100 kB\nMemAvailable: 60 kB".as_bytes());
        assert_eq!(memory, Some(40960));
        assert_eq!(
            used_memory("MemTotal: 10 kB\nMemAvailable: 20 kB".as_bytes()),
            None
        );
        let mut previous = cpu_counters("cpu 50 0 0 50 0 0 0 0".as_bytes());
        let current = cpu_counters("cpu 56 0 0 54 0 0 0 0".as_bytes());
        let row = load_sample(10, 10, &mut previous, current, used_memory("".as_bytes()));
        assert_eq!((row.cpu_permille, row.memory_bytes), (Some(600), None));

        let missing = load_sample(20, 10, &mut previous, cpu_counters("".as_bytes()), memory);
        let resumed = load_sample(
            30,
            10,
            &mut previous,
            Some([70, 0, 0, 60, 0, 0, 0, 0]),
            memory,
        );
        for row in [missing, resumed] {
            assert_eq!((row.cpu_permille, row.memory_bytes), (None, memory));
            assert_eq!(row.interval_ns, Some(10));
        }
        let next = load_sample(
            40,
            10,
            &mut previous,
            Some([79, 0, 0, 61, 0, 0, 0, 0]),
            memory,
        );
        assert_eq!((next.cpu_permille, next.memory_bytes), (Some(900), memory));
    }

    #[test]
    fn a_counter_decrease_hidden_by_other_cpu_time_only_invalidates_one_interval() {
        let mut previous = cpu_counters(b"cpu 50 0 10 40 5 0 0 0".as_slice());
        // Idle grows by six while iowait falls by one.
        let current = cpu_counters(b"cpu 55 0 10 46 4 0 0 0".as_slice());
        let row = load_sample(10, 10, &mut previous, current, Some(1024));
        assert_eq!((row.cpu_permille, row.memory_bytes), (None, Some(1024)));

        let next = cpu_counters(b"cpu 60 0 10 51 4 0 0 0".as_slice());
        let row = load_sample(20, 10, &mut previous, next, None);
        assert_eq!(row.cpu_permille, Some(500));
    }

    #[test]
    fn cpu_samples_distinguish_invalid_deltas_from_idle_and_busy_intervals() {
        let cpu = |busy, idle| [busy, 0, 0, idle, 0, 0, 0, 0];
        let previous = cpu(50, 50);
        assert_eq!(cpu_permille(previous, cpu(61, 49)), None);
        assert_eq!(cpu_permille(previous, cpu(49, 61)), None);
        assert_eq!(cpu_permille(previous, cpu(48, 51)), None);
        assert_eq!(cpu_permille(previous, previous), None);
        assert_eq!(cpu_permille(previous, cpu(50, 60)), Some(0));
        assert_eq!(cpu_permille(previous, cpu(60, 50)), Some(1000));
        assert_eq!(cpu_permille(previous, cpu(54, 56)), Some(400));
        assert_eq!(cpu_permille(cpu(0, 0), cpu(u64::MAX, 0)), Some(1000));
    }

    #[test]
    fn a_busy_session_neither_blocks_nor_disappears_from_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.sock");
        let busy = UnixListener::bind(&path).unwrap();
        rustix::net::listen(&busy, 0).unwrap();
        let _queued = UnixStream::connect(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let root = dir.path().to_owned();
        thread::spawn(move || {
            let _ = tx.send(connect_session(&root, None, &mut Default::default()));
        });
        let (code, message) = rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap_err();
        assert_eq!(code, 4);
        assert!(message.contains("Session 1 is busy"), "{message}");
        assert!(message.contains("No mark was sent"), "{message}");
        assert!(message.contains("new timestamp"), "{message}");

        let _other = UnixListener::bind(dir.path().join("2.sock")).unwrap();
        let mut details = crate::inspector::Details::default();
        let (_, options) = connect_session(dir.path(), None, &mut details).unwrap_err();
        assert_eq!(details.available_session_ids, Some(vec![1, 2]));
        assert!(options.contains("available IDs: 1, 2"), "{options}");
        let explicit = connect_session(dir.path(), Some(1), &mut Default::default()).unwrap_err();
        assert_eq!(explicit, (code, message));
        assert!(connect_session(dir.path(), Some(2), &mut Default::default()).is_ok());
    }

    #[test]
    fn connection_errors_identify_the_session_before_sending_a_mark() {
        let dir = tempfile::tempdir().unwrap();
        let _socket = std::os::unix::net::UnixDatagram::bind(dir.path().join("42.sock")).unwrap();
        for session in [None, Some(42)] {
            let (code, message) =
                connect_session(dir.path(), session, &mut Default::default()).unwrap_err();
            assert_eq!(code, 4);
            for hint in ["session 42", "No mark was sent", "Ready, session"] {
                assert!(message.contains(hint), "{message}");
            }
            assert!(!message.contains(dir.path().to_str().unwrap()));
        }
    }

    #[test]
    fn only_live_sessions_require_disambiguation() {
        let dir = tempfile::tempdir().unwrap();
        let connect = |id| connect_session(dir.path(), id, &mut Default::default());
        let stale = dir.path().join("1.sock");
        drop(UnixListener::bind(&stale).unwrap());
        let (code, message) = connect(None).unwrap_err();
        assert_eq!(code, 4);
        assert!(message.contains("refused the connection"));
        assert!(message.contains("No mark was sent"));
        assert!(!message.contains(dir.path().to_str().unwrap()));

        let live = UnixListener::bind(dir.path().join("2.sock")).unwrap();
        std::os::unix::fs::symlink("2.sock", dir.path().join("4.sock")).unwrap();
        fs::write(dir.path().join("5.sock"), "unrelated").unwrap();
        for id in [4, 5, 99] {
            assert_eq!(connect(Some(id)).unwrap_err(), missing_session(Some(id)));
        }
        let (code, message) = connect(Some(1)).unwrap_err();
        assert_eq!(code, 4);
        assert!(message.contains("Session 1 refused the connection"));
        assert!(message.contains("No mark was sent"));
        assert!(message.contains("Ready, session"));
        assert!(!message.contains(dir.path().to_str().unwrap()));
        let selected = connect(None).unwrap();
        assert_eq!(
            selected.peer_addr().unwrap().as_pathname(),
            live.local_addr().unwrap().as_pathname()
        );
        assert!(stale.exists());

        let other = UnixListener::bind(dir.path().join("3.sock")).unwrap();
        let _third = UnixListener::bind(dir.path().join("10.sock")).unwrap();
        let _unrelated = UnixListener::bind(dir.path().join("other.sock")).unwrap();
        let (code, message) = connect(None).unwrap_err();
        assert_eq!(code, 4);
        assert_eq!(
            message,
            "No mark was sent. Select one running session with --session (available IDs: 2, 3, 10)"
        );
        assert_eq!(
            connect(Some(3)).unwrap().peer_addr().unwrap().as_pathname(),
            other.local_addr().unwrap().as_pathname()
        );
    }

    #[test]
    fn session_cleanup_only_removes_its_original_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.sock");
        let bind = || Session::bind(path.clone()).unwrap();

        drop(bind());
        assert!(!path.try_exists().unwrap());

        let session = bind();
        fs::remove_file(&path).unwrap();
        let replacement = UnixListener::bind(&path).unwrap();
        drop(session);
        UnixStream::connect(&path).unwrap();
        drop(replacement);

        fs::remove_file(&path).unwrap();
        let session = bind();
        fs::remove_file(&path).unwrap();
        fs::write(&path, "keep").unwrap();
        drop(session);
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }
}
