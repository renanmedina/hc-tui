//! Non-blocking host audio playback worker (Linux/Unix WAV-over-stdin backends
//! and macOS `afplay`). All blocking filesystem slicing, process spawning,
//! stderr draining, and child reaping execute on one dedicated background OS
//! thread with latest-generation seek coalescing, keeping the UI loop
//! completely non-blocking. Always compiled so clippy and cross-platform builds
//! verify it, while app tests inject a silent stub spawner.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::file_preview_player::{
    AudioPlayerHandle, FinishedHandle, PlaybackPoll, PlaybackRequest, build_wav_header,
    pcm_slice_range,
};

/// Polling cadence while an audio child is running so natural EOF surfaces
/// promptly without spinning. Idle workers park on the condvar with zero wakes.
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(30);
/// Maximum bytes retained from child stderr for diagnostic reporting; excess
/// stderr is still drained to EOF so the child never blocks on a full pipe.
const MAX_STDERR_CAPTURE_BYTES: usize = 4096;
/// Bounded wait for the stderr drainer after a child has already exited.
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(50);
/// Bounded wait during clean CLI shutdown for active playback teardown/reap.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

static HOST_AUDIO_WORKER: Mutex<Option<HostAudioWorker>> = Mutex::new(None);

#[cfg_attr(test, allow(dead_code))]
pub(super) fn spawn_host_audio_player(
    req: PlaybackRequest,
) -> Result<Box<dyn AudioPlayerHandle>, String> {
    let (_, remaining) = pcm_slice_range(&req);
    if remaining == 0 {
        return Ok(Box::new(FinishedHandle));
    }
    submit_in_slot(&HOST_AUDIO_WORKER, req, || {
        HostAudioWorker::try_new(spawn_platform_backend)
    })
}

pub(super) fn shutdown_host_audio_worker() {
    let worker = {
        let mut guard = HOST_AUDIO_WORKER
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        guard.take()
    };
    if let Some(mut worker) = worker {
        worker.shutdown_bounded(SHUTDOWN_JOIN_TIMEOUT);
    }
}

fn submit_in_slot<F>(
    slot: &Mutex<Option<HostAudioWorker>>,
    req: PlaybackRequest,
    init: F,
) -> Result<Box<dyn AudioPlayerHandle>, String>
where
    F: FnOnce() -> Result<HostAudioWorker, String>,
{
    let mut guard = slot.lock().unwrap_or_else(|err| err.into_inner());
    if guard.is_none() {
        *guard = Some(init()?);
    }
    Ok(guard
        .as_ref()
        .expect("host audio worker initialized")
        .submit(req))
}

struct SpawnedBackend {
    player_name: &'static str,
    child: Child,
    stderr_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    #[cfg(target_os = "macos")]
    _temp_wav: Option<super::file_preview_audio::TempAudioFile>,
}

type BackendStarter = Box<
    dyn Fn(&PlaybackRequest, u64, u64, &Arc<AtomicBool>) -> Result<SpawnedBackend, String>
        + Send
        + 'static,
>;

struct PendingStart {
    generation: u64,
    req: PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: Arc<AtomicBool>,
    kill_gate: Arc<Mutex<Option<i32>>>,
    status: Arc<Mutex<PlaybackPoll>>,
    started_at: Arc<Mutex<Option<Instant>>>,
}

type ActiveCancel = (Arc<AtomicBool>, Arc<Mutex<Option<i32>>>);

struct WorkerState {
    next_generation: u64,
    stop_up_to: u64,
    pending: Option<PendingStart>,
    /// Live playback cancellation handle so explicit shutdown can immediately
    /// cancel in-flight WAV preparation or signal an active child under its
    /// `kill_gate`.
    active_cancel: Option<ActiveCancel>,
    shutdown: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    wake: Condvar,
}

struct WorkerExitSignal(Arc<(Mutex<bool>, Condvar)>);

impl Drop for WorkerExitSignal {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        *lock.lock().unwrap_or_else(|err| err.into_inner()) = true;
        cvar.notify_all();
    }
}

struct HostAudioWorker {
    shared: Arc<WorkerShared>,
    thread: Option<JoinHandle<()>>,
    exited: Arc<(Mutex<bool>, Condvar)>,
}

impl HostAudioWorker {
    fn try_new<F>(starter: F) -> Result<Self, String>
    where
        F: Fn(&PlaybackRequest, u64, u64, &Arc<AtomicBool>) -> Result<SpawnedBackend, String>
            + Send
            + 'static,
    {
        Self::try_new_with_spawn(starter, |f| {
            std::thread::Builder::new()
                .name("hc-audio-worker".into())
                .spawn(f)
        })
    }

    fn try_new_with_spawn<F, S>(starter: F, spawn_thread: S) -> Result<Self, String>
    where
        F: Fn(&PlaybackRequest, u64, u64, &Arc<AtomicBool>) -> Result<SpawnedBackend, String>
            + Send
            + 'static,
        S: FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>,
    {
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(WorkerState {
                next_generation: 0,
                stop_up_to: 0,
                pending: None,
                active_cancel: None,
                shutdown: false,
            }),
            wake: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let starter: BackendStarter = Box::new(starter);
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        let exit_signal = Arc::clone(&exited);
        let thread = spawn_thread(Box::new(move || {
            let _exit_signal = WorkerExitSignal(exit_signal);
            worker_loop(worker_shared, starter);
        }))
        .map_err(|err| format!("Failed to start audio playback worker: {err}"))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            exited,
        })
    }

    fn submit(&self, req: PlaybackRequest) -> Box<dyn AudioPlayerHandle> {
        let (offset, remaining) = pcm_slice_range(&req);
        if remaining == 0 {
            return Box::new(FinishedHandle);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let kill_gate = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(PlaybackPoll::Starting));
        let started_at = Arc::new(Mutex::new(None));

        let generation = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.next_generation = state.next_generation.saturating_add(1);
            let generation = state.next_generation;
            // Supersede any older running or queued playback so rapid seeks
            // coalesce cleanly onto the latest request.
            state.stop_up_to = state.stop_up_to.max(generation.saturating_sub(1));
            if let Some(superseded) = state.pending.replace(PendingStart {
                generation,
                req,
                offset,
                remaining,
                cancelled: Arc::clone(&cancelled),
                kill_gate: Arc::clone(&kill_gate),
                status: Arc::clone(&status),
                started_at: Arc::clone(&started_at),
            }) {
                superseded.cancelled.store(true, Ordering::Release);
                *superseded
                    .status
                    .lock()
                    .unwrap_or_else(|err| err.into_inner()) = PlaybackPoll::Finished;
            }
            generation
        };
        self.shared.wake.notify_all();

        Box::new(HostWorkerHandle {
            generation,
            shared: Arc::clone(&self.shared),
            cancelled,
            kill_gate,
            status,
            started_at,
        })
    }

    /// Signals shutdown, cancels any active preparation/child under `kill_gate`,
    /// and waits up to `timeout` for the worker thread to finish reaping.
    fn shutdown_bounded(&mut self, timeout: Duration) -> bool {
        let active_cancel = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.shutdown = true;
            state.stop_up_to = u64::MAX;
            if let Some(pending) = state.pending.take() {
                pending.cancelled.store(true, Ordering::Release);
            }
            state.active_cancel.clone()
        };
        if let Some((cancelled, kill_gate)) = active_cancel {
            cancelled.store(true, Ordering::Release);
            signal_under_gate(&kill_gate);
        }
        self.shared.wake.notify_all();
        let (lock, cvar) = &*self.exited;
        let guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        let (done, _) = cvar
            .wait_timeout_while(guard, timeout, |exited| !*exited)
            .unwrap_or_else(|err| err.into_inner());
        if *done {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            true
        } else {
            false
        }
    }
}

impl Drop for HostAudioWorker {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.shutdown_bounded(Duration::from_secs(2));
        }
    }
}

struct HostWorkerHandle {
    generation: u64,
    shared: Arc<WorkerShared>,
    cancelled: Arc<AtomicBool>,
    kill_gate: Arc<Mutex<Option<i32>>>,
    status: Arc<Mutex<PlaybackPoll>>,
    started_at: Arc<Mutex<Option<Instant>>>,
}

impl AudioPlayerHandle for HostWorkerHandle {
    fn poll_status(&mut self) -> PlaybackPoll {
        self.status
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    fn started_at(&self) -> Option<Instant> {
        *self
            .started_at
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    fn stop(&mut self) {
        // Mark cancelled before touching `kill_gate` so a concurrently
        // finishing spawn cannot publish a PID after we checked. Hold
        // `kill_gate` across the non-blocking `SIGKILL` syscall so the worker
        // cannot reap the child and allow OS PID reuse before signalling.
        self.cancelled.store(true, Ordering::Release);
        signal_under_gate(&self.kill_gate);
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.generation == self.generation)
            {
                state.pending = None;
            }
            state.stop_up_to = state.stop_up_to.max(self.generation);
        }
        self.shared.wake.notify_all();
    }
}

impl Drop for HostWorkerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct RunningPlayback {
    generation: u64,
    player_name: &'static str,
    child: Child,
    kill_gate: Arc<Mutex<Option<i32>>>,
    stderr_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    cancelled: Arc<AtomicBool>,
    status: Arc<Mutex<PlaybackPoll>>,
    #[cfg(target_os = "macos")]
    _temp_wav: Option<super::file_preview_audio::TempAudioFile>,
}

impl RunningPlayback {
    fn terminate_and_reap(mut self) {
        self.cancelled.store(true, Ordering::Release);
        signal_under_gate(&self.kill_gate);
        // `kill_gate` is now `None` and unlocked; blocking `wait()` runs
        // exclusively on the worker thread with zero risk of a concurrent
        // caller signalling a recycled PID.
        let _ = self.child.wait();
        // `_temp_wav` drops here, strictly after `afplay` has been reaped.
    }
}

/// Takes any live PID under `kill_gate` and delivers a non-blocking `SIGKILL`
/// while still holding the mutex so reaping (`try_wait()`/`wait()`) is
/// strictly serialized after the signal syscall returns.
fn signal_under_gate(kill_gate: &Mutex<Option<i32>>) -> bool {
    let mut gate = kill_gate.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(pid) = gate.take() {
        send_sigkill(pid);
        true
    } else {
        false
    }
}

fn worker_loop(shared: Arc<WorkerShared>, starter: BackendStarter) {
    let mut active: Option<RunningPlayback> = None;

    loop {
        if let Some(running) = active.as_ref() {
            let should_stop = {
                let state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                state.shutdown
                    || state.pending.is_some()
                    || running.generation <= state.stop_up_to
                    || running.cancelled.load(Ordering::Acquire)
            };
            if should_stop {
                shared
                    .state
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .active_cancel = None;
                if let Some(running) = active.take() {
                    running.terminate_and_reap();
                }
                continue;
            }

            let wait_result = {
                let running = active.as_mut().expect("active playback checked above");
                let mut gate = running
                    .kill_gate
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                let res = running.child.try_wait();
                if !matches!(res, Ok(None)) {
                    *gate = None;
                }
                res
            };

            match wait_result {
                Ok(None) => {
                    let state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                    if state.shutdown
                        || state.pending.is_some()
                        || active
                            .as_ref()
                            .is_some_and(|r| r.generation <= state.stop_up_to)
                    {
                        continue;
                    }
                    let _ = shared.wake.wait_timeout(state, ACTIVE_POLL_INTERVAL);
                }
                Ok(Some(exit_status)) => {
                    shared
                        .state
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .active_cancel = None;
                    let running = active.take().expect("active playback present");
                    let poll = if exit_status.success() || running.cancelled.load(Ordering::Acquire)
                    {
                        PlaybackPoll::Finished
                    } else {
                        let detail = running
                            .stderr_rx
                            .and_then(|rx| rx.recv_timeout(STDERR_DRAIN_WAIT).ok().flatten())
                            .unwrap_or_else(|| format!("exited with {exit_status}"));
                        PlaybackPoll::Failed(format!("{}: {detail}", running.player_name))
                    };
                    *running.status.lock().unwrap_or_else(|err| err.into_inner()) = poll;
                }
                Err(err) => {
                    shared
                        .state
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .active_cancel = None;
                    let running = active.take().expect("active playback present");
                    let poll = if running.cancelled.load(Ordering::Acquire) {
                        PlaybackPoll::Finished
                    } else {
                        PlaybackPoll::Failed(format!("{}: {err}", running.player_name))
                    };
                    *running.status.lock().unwrap_or_else(|err| err.into_inner()) = poll;
                }
            }
            continue;
        }

        let pending = {
            let mut state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
            loop {
                if let Some(pending) = state.pending.take() {
                    if state.shutdown
                        || pending.generation <= state.stop_up_to
                        || pending.cancelled.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    state.active_cancel = Some((
                        Arc::clone(&pending.cancelled),
                        Arc::clone(&pending.kill_gate),
                    ));
                    break Some(pending);
                }
                if state.shutdown {
                    break None;
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(|err| err.into_inner());
            }
        };

        let Some(pending) = pending else {
            break;
        };

        match starter(
            &pending.req,
            pending.offset,
            pending.remaining,
            &pending.cancelled,
        ) {
            Ok(mut spawned) => {
                let raw_pid = i32::try_from(spawned.child.id()).ok();
                let aborted = {
                    let mut gate = pending
                        .kill_gate
                        .lock()
                        .unwrap_or_else(|err| err.into_inner());
                    if pending.cancelled.load(Ordering::Acquire) {
                        true
                    } else {
                        *gate = raw_pid;
                        false
                    }
                };
                let superseded = aborted || {
                    let state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                    state.shutdown
                        || state.pending.is_some()
                        || pending.generation <= state.stop_up_to
                };
                if superseded {
                    shared
                        .state
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .active_cancel = None;
                    if !signal_under_gate(&pending.kill_gate) {
                        let _ = spawned.child.kill();
                    }
                    let _ = spawned.child.wait();
                } else {
                    *pending
                        .started_at
                        .lock()
                        .unwrap_or_else(|err| err.into_inner()) = Some(Instant::now());
                    *pending.status.lock().unwrap_or_else(|err| err.into_inner()) =
                        PlaybackPoll::Running;
                    active = Some(RunningPlayback {
                        generation: pending.generation,
                        player_name: spawned.player_name,
                        child: spawned.child,
                        kill_gate: pending.kill_gate,
                        stderr_rx: spawned.stderr_rx,
                        cancelled: pending.cancelled,
                        status: pending.status,
                        #[cfg(target_os = "macos")]
                        _temp_wav: spawned._temp_wav,
                    });
                }
            }
            Err(err) => {
                shared
                    .state
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .active_cancel = None;
                if !pending.cancelled.load(Ordering::Acquire) {
                    *pending.status.lock().unwrap_or_else(|err| err.into_inner()) =
                        PlaybackPoll::Failed(err);
                }
            }
        }
    }
}

#[cfg(unix)]
fn send_sigkill(pid: i32) {
    if pid > 0 {
        // SAFETY: `pid` is taken while holding `kill_gate`, which is cleared
        // before `child.try_wait()` or `child.wait()` reaps the process, so the
        // PID cannot have been recycled by the OS.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn send_sigkill(_pid: i32) {}

fn spawn_stderr_drain(
    stderr: Option<ChildStderr>,
) -> Option<std::sync::mpsc::Receiver<Option<String>>> {
    let mut stderr = stderr?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("hc-audio-stderr".into())
        .spawn(move || {
            let mut captured = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if captured.len() < MAX_STDERR_CAPTURE_BYTES {
                            let take = (MAX_STDERR_CAPTURE_BYTES - captured.len()).min(n);
                            captured.extend_from_slice(&buf[..take]);
                        }
                    }
                }
            }
            let _ = tx.send(first_nonempty_line(&captured));
        });
    Some(rx)
}

fn first_nonempty_line(buf: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(buf);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

#[cfg_attr(test, allow(dead_code))]
fn spawn_platform_backend(
    req: &PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: &Arc<AtomicBool>,
) -> Result<SpawnedBackend, String> {
    #[cfg(target_os = "macos")]
    {
        spawn_macos_afplay(req, offset, remaining, cancelled)
    }
    #[cfg(not(target_os = "macos"))]
    {
        spawn_stdin_wav_player(req, offset, remaining, cancelled)
    }
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn spawn_macos_afplay(
    req: &PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: &Arc<AtomicBool>,
) -> Result<SpawnedBackend, String> {
    let program = find_in_path("afplay")
        .or_else(|| {
            let sys = PathBuf::from("/usr/bin/afplay");
            sys.is_file().then_some(sys)
        })
        .ok_or_else(|| "No host audio player found (afplay missing)".to_owned())?;
    let (temp_wav, mut out) = super::file_preview_audio::create_private_temp_file("wav")?;
    let data_bytes = remaining.min(u64::from(u32::MAX - 36)) as u32;
    let header = build_wav_header(req.sample_rate, req.channels, data_bytes);
    out.write_all(&header)
        .map_err(|err| format!("Failed to prepare WAV playback buffer: {err}"))?;
    let mut src = std::fs::File::open(&req.pcm_path)
        .map_err(|err| format!("Failed to read decoded audio buffer: {err}"))?;
    src.seek(SeekFrom::Start(offset))
        .map_err(|err| format!("Failed to seek decoded audio buffer: {err}"))?;
    let mut left = usize::try_from(data_bytes).unwrap_or(0);
    let mut buf = [0u8; 64 * 1024];
    while left > 0 {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        let want = buf.len().min(left);
        let n = src
            .read(&mut buf[..want])
            .map_err(|err| format!("Failed to read decoded audio buffer: {err}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|err| format!("Failed to write WAV playback slice: {err}"))?;
        left -= n;
    }
    out.flush()
        .map_err(|err| format!("Failed to flush WAV playback slice: {err}"))?;
    drop(out);
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }

    let mut child = Command::new(program)
        .arg(temp_wav.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("afplay: {err}"))?;
    let stderr_rx = spawn_stderr_drain(child.stderr.take());
    Ok(SpawnedBackend {
        player_name: "afplay",
        child,
        stderr_rx,
        _temp_wav: Some(temp_wav),
    })
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn spawn_stdin_wav_player(
    req: &PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: &Arc<AtomicBool>,
) -> Result<SpawnedBackend, String> {
    let Some((name, program, args)) = detect_stdin_wav_player() else {
        return Err(
            "No host audio player found (install pipewire, pulseaudio, ffmpeg, sox, or alsa-utils)"
                .into(),
        );
    };
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("{name}: {err}"))?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{name}: failed to open audio input pipe"));
    };
    let stderr_rx = spawn_stderr_drain(child.stderr.take());
    let cancel_thread = Arc::clone(cancelled);
    let pcm_path = req.pcm_path.clone();
    let sample_rate = req.sample_rate;
    let channels = req.channels;
    let data_bytes = remaining.min(u64::from(u32::MAX - 36)) as u32;

    let _ = std::thread::Builder::new()
        .name("hc-audio-feed".into())
        .spawn(move || {
            let Ok(mut src) = std::fs::File::open(pcm_path) else {
                return;
            };
            if src.seek(SeekFrom::Start(offset)).is_err() {
                return;
            }
            let header = build_wav_header(sample_rate, channels, data_bytes);
            if stdin.write_all(&header).is_err() {
                return;
            }
            let mut left = usize::try_from(data_bytes).unwrap_or(0);
            let mut buf = [0u8; 16 * 1024];
            while left > 0 && !cancel_thread.load(Ordering::Relaxed) {
                let want = buf.len().min(left);
                match src.read(&mut buf[..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdin.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        left -= n;
                    }
                }
            }
            let _ = stdin.flush();
        });

    Ok(SpawnedBackend {
        player_name: name,
        child,
        stderr_rx,
    })
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn detect_stdin_wav_player() -> Option<(&'static str, PathBuf, &'static [&'static str])> {
    if pipewire_socket_present()
        && let Some(path) = find_in_path("pw-play")
    {
        return Some(("pw-play", path, &["-"]));
    }
    const CANDIDATES: &[(&str, &[&str])] = &[
        ("paplay", &[]),
        ("pw-play", &["-"]),
        (
            "ffplay",
            &["-nodisp", "-autoexit", "-loglevel", "error", "-i", "pipe:0"],
        ),
        ("play", &["-q", "-t", "wav", "-"]),
        ("aplay", &["-q", "-t", "wav", "-"]),
    ];
    for &(name, args) in CANDIDATES {
        if let Some(path) = find_in_path(name) {
            return Some((name, path, args));
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn pipewire_socket_present() -> bool {
    if std::env::var_os("PIPEWIRE_REMOTE").is_some() {
        return true;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .is_some_and(|dir| dir.join("pipewire-0").exists())
}

#[cfg_attr(test, allow(dead_code))]
fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
#[cfg_attr(test, allow(dead_code))]
fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
#[cfg_attr(test, allow(dead_code))]
fn is_executable_file(path: &std::path::Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn sample_req(start_ms: u64) -> PlaybackRequest {
        PlaybackRequest {
            pcm_path: PathBuf::from("/dev/null"),
            sample_rate: 8000,
            channels: 1,
            pcm_bytes: 160_000,
            start_ms,
        }
    }

    #[test]
    fn rapid_seeks_coalesce_to_latest_generation_off_loop() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let started = Arc::new(Mutex::new(Vec::<u64>::new()));
        let started_clone = Arc::clone(&started);

        let worker = HostAudioWorker::try_new(move |req, _offset, _remaining, _cancelled| {
            let mut log = started_clone.lock().unwrap();
            log.push(req.start_ms);
            let first = log.len() == 1;
            drop(log);
            if first {
                let _ = entered_tx.send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2));
            }
            let mut child = Command::new("sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let stderr_rx = spawn_stderr_drain(child.stderr.take());
            Ok(SpawnedBackend {
                player_name: "stub",
                child,
                stderr_rx,
                #[cfg(target_os = "macos")]
                _temp_wav: None,
            })
        })
        .expect("worker starts");

        let mut h1 = worker.submit(sample_req(0));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker enters first start");

        // Rapidly queue four seeks while the first start is still executing.
        let mut h2 = worker.submit(sample_req(1000));
        let mut h3 = worker.submit(sample_req(2000));
        let mut h4 = worker.submit(sample_req(3000));
        let mut h5 = worker.submit(sample_req(4000));
        assert_eq!(h2.poll_status(), PlaybackPoll::Finished);
        assert_eq!(h3.poll_status(), PlaybackPoll::Finished);
        assert_eq!(h4.poll_status(), PlaybackPoll::Finished);

        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(2);
        while matches!(
            h5.poll_status(),
            PlaybackPoll::Starting | PlaybackPoll::Running
        ) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(h5.poll_status(), PlaybackPoll::Finished);
        h1.stop();

        let log = started.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![0, 4000],
            "intermediate seeks must be coalesced away"
        );
    }

    #[test]
    fn stop_returns_immediately_without_blocking_on_child_wait() {
        let (spawned_tx, spawned_rx) = mpsc::channel();
        let worker = HostAudioWorker::try_new(move |_req, _offset, _remaining, _cancelled| {
            let mut child = Command::new("sh")
                .args(["-c", "sleep 30"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let stderr_rx = spawn_stderr_drain(child.stderr.take());
            let _ = spawned_tx.send(());
            Ok(SpawnedBackend {
                player_name: "stub",
                child,
                stderr_rx,
                #[cfg(target_os = "macos")]
                _temp_wav: None,
            })
        })
        .expect("worker starts");

        let mut handle = worker.submit(sample_req(0));
        spawned_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("child spawned");

        let start = Instant::now();
        handle.stop();
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "stop() must stay non-blocking on the UI thread"
        );
    }

    #[test]
    fn verbose_stderr_on_failure_drains_without_deadlock_and_surfaces_first_line() {
        let worker = HostAudioWorker::try_new(move |_req, _offset, _remaining, _cancelled| {
            // Emit >128 KiB to stderr (larger than Linux pipe buffer) before failing.
            let mut child = Command::new("sh")
                .args([
                    "-c",
                    "printf 'audio device busy\\n' >&2; head -c 140000 /dev/zero | tr '\\0' 'x' >&2; exit 2",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let stderr_rx = spawn_stderr_drain(child.stderr.take());
            Ok(SpawnedBackend {
                player_name: "stub-audio",
                child,
                stderr_rx,
                #[cfg(target_os = "macos")]
                _temp_wav: None,
            })
        })
        .expect("worker starts");

        let mut handle = worker.submit(sample_req(0));
        let deadline = Instant::now() + Duration::from_secs(3);
        let status = loop {
            let poll = handle.poll_status();
            if !matches!(poll, PlaybackPoll::Starting | PlaybackPoll::Running)
                || Instant::now() >= deadline
            {
                break poll;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status,
            PlaybackPoll::Failed("stub-audio: audio device busy".into())
        );
    }

    #[test]
    fn starting_state_holds_progress_until_backend_publishes_started_at() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let worker = Arc::new(
            HostAudioWorker::try_new(move |_req, _offset, _remaining, _cancelled| {
                let _ = entered_tx.send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2));
                let mut child = Command::new("sh")
                    .args(["-c", "sleep 30"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let stderr_rx = spawn_stderr_drain(child.stderr.take());
                Ok(SpawnedBackend {
                    player_name: "stub",
                    child,
                    stderr_rx,
                    #[cfg(target_os = "macos")]
                    _temp_wav: None,
                })
            })
            .expect("worker starts"),
        );

        let (temp_pcm, mut pcm_file) =
            super::super::file_preview_audio::create_private_temp_file("pcm").unwrap();
        pcm_file.write_all(&vec![0u8; 160_000]).unwrap();
        drop(pcm_file);
        let loaded = super::super::file_preview_audio::LoadedAudio::new(
            "WAV",
            8_000,
            1,
            10_000,
            160_000,
            160_000,
            vec![0; 16],
            Arc::new(temp_pcm),
        );
        let mut state = super::super::file_preview_player::AudioPreviewState::new(loaded);
        let worker_for_spawner = Arc::clone(&worker);
        let spawner: super::super::file_preview_player::AudioPlayerSpawner =
            Arc::new(move |req| Ok(worker_for_spawner.submit(req)));

        let t0 = Instant::now();
        state.play(t0, &spawner);
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered backend startup");

        // While backend preparation is still blocked in Starting, progress must
        // not drift forward even as wall-clock time advances.
        assert_eq!(
            state.position_ms(t0 + Duration::from_secs(3)),
            0,
            "progress clock must stay at base position during backend startup"
        );
        let before_release = Instant::now();
        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            state.tick(Instant::now());
            if state.position_ms(Instant::now() + Duration::from_millis(500)) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let pos_after = state.position_ms(before_release + Duration::from_millis(500));
        assert!(
            pos_after > 0 && pos_after <= 500,
            "once Running, progress must measure from actual start: {pos_after}ms"
        );
        state.stop();
    }

    #[test]
    fn thread_spawn_failure_propagates_error_without_caching_dead_worker() {
        let slot: Mutex<Option<HostAudioWorker>> = Mutex::new(None);
        let err = match submit_in_slot(&slot, sample_req(0), || {
            HostAudioWorker::try_new_with_spawn(
                |_req, _offset, _remaining, _cancelled| Err("unused".into()),
                |_f| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "resource temporarily unavailable",
                    ))
                },
            )
        }) {
            Ok(_) => panic!("thread spawn failure must return Err"),
            Err(err) => err,
        };
        assert!(
            err.contains("Failed to start audio playback worker"),
            "{err}"
        );
        assert!(
            slot.lock().unwrap().is_none(),
            "failed startup must never cache a dead worker"
        );

        // A later attempt on the same slot recovers cleanly.
        let mut handle = submit_in_slot(&slot, sample_req(0), || {
            HostAudioWorker::try_new(|_req, _offset, _remaining, _cancelled| {
                let mut child = Command::new("sh")
                    .args(["-c", "exit 0"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let stderr_rx = spawn_stderr_drain(child.stderr.take());
                Ok(SpawnedBackend {
                    player_name: "stub",
                    child,
                    stderr_rx,
                    #[cfg(target_os = "macos")]
                    _temp_wav: None,
                })
            })
        })
        .expect("subsequent start succeeds");
        let deadline = Instant::now() + Duration::from_secs(2);
        while matches!(
            handle.poll_status(),
            PlaybackPoll::Starting | PlaybackPoll::Running
        ) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(handle.poll_status(), PlaybackPoll::Finished);
    }

    #[test]
    fn shutdown_bounded_cancels_startup_prep_and_reaps_running_child_promptly() {
        // Case 1: quit during slow WAV preparation / startup.
        let (prep_tx, prep_rx) = mpsc::channel();
        let mut prep_worker =
            HostAudioWorker::try_new(move |_req, _offset, _remaining, cancelled| {
                let _ = prep_tx.send(());
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err("cancelled".into())
            })
            .expect("prep worker starts");
        let _h = prep_worker.submit(sample_req(0));
        prep_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered prep");
        let started = Instant::now();
        assert!(
            prep_worker.shutdown_bounded(Duration::from_secs(2)),
            "bounded shutdown must finish cleanly when prep respects cancellation"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "shutdown during prep took too long: {:?}",
            started.elapsed()
        );

        // Case 2: quit while a backend child is actively running.
        let (child_tx, child_rx) = mpsc::channel();
        let mut run_worker =
            HostAudioWorker::try_new(move |_req, _offset, _remaining, _cancelled| {
                let mut child = Command::new("sh")
                    .args(["-c", "sleep 30"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let stderr_rx = spawn_stderr_drain(child.stderr.take());
                let _ = child_tx.send(());
                Ok(SpawnedBackend {
                    player_name: "stub",
                    child,
                    stderr_rx,
                    #[cfg(target_os = "macos")]
                    _temp_wav: None,
                })
            })
            .expect("run worker starts");
        let mut h2 = run_worker.submit(sample_req(0));
        child_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("child spawned");
        let wait_running = Instant::now() + Duration::from_secs(2);
        while h2.poll_status() == PlaybackPoll::Starting && Instant::now() < wait_running {
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        assert!(
            run_worker.shutdown_bounded(Duration::from_secs(2)),
            "bounded shutdown must terminate and reap running child promptly"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "shutdown during playback took too long: {:?}",
            started.elapsed()
        );
    }
}
