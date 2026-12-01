mod evidence;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, BufWriter, Write},
    mem::MaybeUninit,
    os::fd::AsFd,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::ExitStatusExt,
    },
    path::Path,
    process::{self, Command, Stdio},
    thread,
    time::Duration,
};

fn clock_ns(clock: libc::clockid_t) -> io::Result<u64> {
    let mut stamp = MaybeUninit::<libc::timespec>::uninit();
    // libc initializes the C timespec only when clock_gettime succeeds.
    if unsafe { libc::clock_gettime(clock, stamp.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stamp = unsafe { stamp.assume_init() };
    u64::try_from(stamp.tv_sec)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .and_then(|base| base.checked_add(u64::try_from(stamp.tv_nsec).ok()?))
        .ok_or_else(|| io::Error::other("invalid platform clock value"))
}

fn peak_rss_bytes() -> io::Result<u64> {
    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    // getrusage writes the full structure on successful return.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let usage = unsafe { usage.assume_init() };
    let multiplier = if cfg!(target_os = "macos") { 1 } else { 1024 };
    u64::try_from(usage.ru_maxrss)
        .ok()
        .and_then(|rss| rss.checked_mul(multiplier))
        .ok_or_else(|| io::Error::other("invalid peak RSS"))
}

type FileIdentity = (u64, u64, u64, i64, i64, i64, i64);

fn identity(meta: &Metadata) -> FileIdentity {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Body {
    bytes: u64,
    sha256: String,
}

fn inspect_file(path: &Path) -> io::Result<Body> {
    inspect_stamped_file(path, None)
}

fn inspect_stamped_file(path: &Path, expected: Option<FileIdentity>) -> io::Result<Body> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    if expected.is_some_and(|stamp| stamp != identity(&before)) {
        return Err(io::Error::other("pool archive identity changed"));
    }
    let mut digest = Sha256::new();
    let bytes = io::copy(&mut file, &mut digest)?;
    let after = file.metadata()?;
    if bytes != before.len()
        || identity(&before) != identity(&after)
        || identity(&before) != identity(&fs::symlink_metadata(path)?)
    {
        return Err(io::Error::other("file changed during the complete read"));
    }
    Ok(Body {
        bytes,
        sha256: format!("{:x}", digest.finalize()),
    })
}

fn emit(output: &mut impl Write, record: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, record)?;
    writeln!(output)?;
    output.flush()
}

fn expected_file(text: &OsStr) -> io::Result<Body> {
    let text = text
        .to_str()
        .ok_or_else(|| io::Error::other("non-UTF-8 file witness"))?;
    let witness: Body = serde_json::from_str(text)?;
    if witness.sha256.len() != 64
        || !witness
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(io::Error::other("invalid file size/hash witness"));
    }
    Ok(witness)
}

fn read_loop(
    path: &Path,
    expected: &Body,
    control: &Path,
    output: &mut impl Write,
) -> io::Result<()> {
    let stop_path = control.with_extension("stop");
    let phase_path = control.with_extension("phase");
    while !stop_path.try_exists()? {
        let started = clock_ns(libc::CLOCK_REALTIME)?;
        let phase = fs::read_to_string(&phase_path)?;
        let cpu = clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID)?;
        let start_tick = clock_ns(libc::CLOCK_MONOTONIC)?;
        let (actual, result, error) = match inspect_file(path) {
            Ok(actual) if &actual == expected => (Some(actual), "ok", None),
            Ok(actual) => (Some(actual), "mismatch", None),
            Err(error) => (None, "fail", Some(error.to_string())),
        };
        let end_tick = clock_ns(libc::CLOCK_MONOTONIC)?;
        let ended = clock_ns(libc::CLOCK_REALTIME)?;
        let cpu_ns = clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID)? - cpu;
        emit(
            output,
            &json!({
                "kind": "read",
                "started_ns": started,
                "ended_ns": ended,
                "elapsed_ns": end_tick - start_tick,
                "started_monotonic_ns": start_tick,
                "ended_monotonic_ns": end_tick,
                "cpu_ns": cpu_ns,
                "phase_start": phase.trim(),
                "phase_end": fs::read_to_string(&phase_path)?.trim(),
                "result": result,
                "actual": actual,
                "error": error,
                "peak_rss_bytes": peak_rss_bytes()?,
            }),
        )?;
        thread::sleep(Duration::from_millis(200));
    }
    emit(
        output,
        &json!({"kind": "reader-stopped", "ended_ns": clock_ns(libc::CLOCK_REALTIME)?, "pid": process::id()}),
    )
}

fn command_output(bytes: Vec<u8>) -> io::Result<String> {
    // Keep the text-mode newline handling used by the previous observer.
    String::from_utf8(bytes)
        .map(|text| text.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(io::Error::other)
}

fn action(program: &OsStr, arguments: &[OsString], journal: &mut impl Write) -> io::Result<()> {
    let command: Vec<_> = std::iter::once(program)
        .chain(arguments.iter().map(OsString::as_os_str))
        .map(|part| {
            part.to_str()
                .ok_or_else(|| io::Error::other("non-UTF-8 action argument"))
        })
        .collect::<io::Result<_>>()?;
    let started = clock_ns(libc::CLOCK_REALTIME)?;
    let start_tick = clock_ns(libc::CLOCK_MONOTONIC)?;
    let output = Command::new(program)
        .args(arguments)
        .stdin(Stdio::inherit())
        .output()?;
    let ended = clock_ns(libc::CLOCK_REALTIME)?;
    let end_tick = clock_ns(libc::CLOCK_MONOTONIC)?;
    let exit_code = output
        .status
        .code()
        .or_else(|| output.status.signal().map(|n| -n))
        .ok_or_else(|| io::Error::other("native action lacks a terminal status"))?;
    emit(
        journal,
        &json!({
            "started_ns": started,
            "ended_ns": ended,
            "started_monotonic_ns": start_tick,
            "ended_monotonic_ns": end_tick,
            "command": command,
            "exit_code": exit_code,
            "stdout": command_output(output.stdout)?,
            "stderr": command_output(output.stderr)?,
        }),
    )
}

fn run() -> io::Result<()> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    // Stdout can discard EBADF. Write to a duplicate descriptor so failed journals stay failed.
    let mut journal = BufWriter::new(File::from(io::stdout().as_fd().try_clone_to_owned()?));
    match arguments.as_slice() {
        [mode] if mode == "--source-sha256" => {
            writeln!(journal, "{}", env!("OBSERVER_SOURCE_SHA256"))?;
            journal.flush()
        }
        [mode] if mode == "evidence" => evidence::run(io::stdin().lock(), &mut journal),
        [mode, limit] if mode == "copy-stream" => {
            let limit = limit
                .to_str()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or_else(|| io::Error::other("invalid stream byte limit"))?;
            let mut input = io::stdin().lock();
            let bytes = if limit == 0 {
                io::copy(&mut input, &mut journal)?
            } else {
                io::copy(&mut std::io::Read::take(input, limit), &mut journal)?
            };
            journal.flush()?;
            if bytes == 0 || (limit != 0 && bytes != limit) {
                return Err(io::Error::other(
                    "stream ended before the expected byte boundary",
                ));
            }
            emit(&mut io::stderr().lock(), &json!({"bytes": bytes}))
        }
        [mode, file, expected, control] if mode == "read" => read_loop(
            Path::new(file),
            &expected_file(expected)?,
            Path::new(control),
            &mut journal,
        ),
        [mode, program, rest @ ..] if mode == "action" => action(program, rest, &mut journal),
        _ => Err(io::Error::other(
            "usage: zfs-observe read FILE EXPECTED_JSON CONTROL | action COMMAND [ARGS] | evidence | copy-stream LIMIT_BYTES | --source-sha256",
        )),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("zfs-observe: {error}");
        process::exit(1);
    }
}
