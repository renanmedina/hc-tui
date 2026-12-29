// Derived from herdr src/client/clipboard_images.rs and the
// `clipboard_image_target` block of src/client/shell/input.rs
// (Apache-2.0).
//! The R9 clipboard-image bridge: on remote-capable endpoints the
//! configured paste key, an empty bracketed paste, or a dropped image
//! path uploads the local image through `terminal.put` — or, on a core
//! advertising `put_chunks` across the SSH link, in acknowledged pieces —
//! and pastes the returned path with the normal pane paste.

use super::*;

/// The terminal an image upload targets — the reference's
/// `ClientClipboardImageTarget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ImagePasteTarget {
    Pane(String),
    Popup(String),
}

impl ImagePasteTarget {
    fn terminal(&self) -> &str {
        match self {
            Self::Pane(terminal) | Self::Popup(terminal) => terminal,
        }
    }
}

/// Target identity captured when an image-paste gesture begins so a terminal
/// restart or core switch during the async clipboard read cannot redirect the
/// upload onto a replacement incarnation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CapturedImageTarget {
    pub(super) target: ImagePasteTarget,
    pub(super) core_id: Option<String>,
    pub(super) created_ms: Option<u64>,
}

/// One image read in flight: the target it resolved, the gesture that
/// started it and the terminal input held behind it, in order. `held[0]`
/// is always that trigger — a miss replays it first so the program sees
/// the original input order.
pub(super) struct ImageRead {
    pub(super) seq: u64,
    pub(super) captured: CapturedImageTarget,
    /// The hold bound: past it the read resolves as a miss and a late
    /// worker result lands dead.
    pub(super) deadline: Instant,
    pub(super) held: std::collections::VecDeque<UiEvent>,
}

/// A finished worker read. `seq` matches it to the in-flight read.
pub(super) struct ImageReadDone {
    pub(super) seq: u64,
    pub(super) read: crate::clipboard::ClipboardRead,
}

/// The clipboard-image reader seam — `Send + Sync` because the read
/// runs on a blocking worker thread.
pub(super) type ImageReader = Arc<dyn Fn() -> crate::clipboard::ClipboardRead + Send + Sync>;

/// The dropped-file reader seam — `Send + Sync` because the read runs
/// on a blocking worker thread.
pub(super) type DropReader =
    Arc<dyn Fn(&std::path::Path, &'static str) -> crate::clipboard::ClipboardRead + Send + Sync>;

impl App {
    /// The client-side facts of `endpoint_accepts_local_images`: the
    /// clipboard lives on this machine while the program may not.
    /// `remote` is `--remote`; `over_ssh` is this client itself running
    /// inside an SSH session. The third arm — a `machine/tN` focused
    /// terminal — is checked per target.
    pub fn set_image_paste_context(&mut self, remote: bool, over_ssh: bool) {
        self.image_paste_remote = remote;
        self.image_paste_over_ssh = over_ssh;
    }

    /// `endpoint_accepts_local_images` for the resolved target.
    fn image_bridge_applies(&self, terminal: &str) -> bool {
        self.image_paste_remote || self.image_paste_over_ssh || terminal.contains('/')
    }

    /// The reference `clipboard_image_target`: derived from `OverlayPlan` so a
    /// modal sitting above a popup (such as Quick Preview or UpdateModal)
    /// blocks image paste into the hidden popup underneath.
    pub(super) fn clipboard_image_target(&self) -> Option<ImagePasteTarget> {
        match super::overlay::OverlayPlan::from_app(self).topmost {
            Some(super::overlay::OverlayKind::Popup) => self
                .popup
                .as_ref()
                .map(|popup| ImagePasteTarget::Popup(popup.terminal.clone())),
            None if self.mode == Mode::Normal && !self.prefix.armed() => {
                self.focused.clone().map(ImagePasteTarget::Pane)
            }
            _ => None,
        }
    }

    /// Does this key press match `keys.remote_image_paste`? An empty
    /// configured value disables the trigger.
    fn image_paste_trigger_matches(&self, key: &input::TerminalKey) -> bool {
        self.shell.remote_image_paste_key.is_some_and(|combo| {
            crate::config::terminal_key_matches_combo(&crate::input::terminal_key_of(key), combo)
        })
    }

    /// The press/repeat arm of `route_key_press`: a configured-trigger
    /// press starts an upload and is consumed; a re-dispatched repeat
    /// is swallowed only when the suppress set recorded its press.
    /// `None` means the key continues into normal routing — the program
    /// sees it unchanged, including an orphan repeat.
    pub(super) fn route_image_paste_key(&mut self, key: &input::TerminalKey) -> Option<()> {
        if self.sync_core_drift() {
            return None;
        }
        if self.image_read_replay || !self.image_paste_trigger_matches(key) {
            return None;
        }
        match key.input.action {
            hc_vt::Action::Repeat => self
                .image_paste_suppress
                .contains(&key.identity())
                .then_some(()),
            hc_vt::Action::Press if self.start_clipboard_image_paste(key) => {
                // Only a release-reporting host can ever send the
                // release — legacy hosts must not grow the set.
                if self.host_reports_key_releases {
                    self.image_paste_suppress.insert(key.identity());
                }
                Some(())
            }
            hc_vt::Action::Press => {
                // Matched but not consumed — drop any stale suppress
                // entry so a following repeat routes normally.
                self.image_paste_suppress.remove(&key.identity());
                None
            }
            _ => None,
        }
    }

    /// The key trigger: read the clipboard for the resolved target on a
    /// blocking worker. `true` consumed the press — it waits in `held`
    /// until the read says whether the program should see it.
    fn start_clipboard_image_paste(&mut self, key: &input::TerminalKey) -> bool {
        let Some(target) = self.clipboard_image_target() else {
            return false;
        };
        if !self.image_bridge_applies(target.terminal()) {
            return false;
        }
        let reader = Arc::clone(&self.image_paste_reader);
        self.start_image_read(target, UiEvent::Key(key.clone()), move || reader())
    }

    /// The paste-arm of `UiEvent::Paste`: an empty bracketed paste is
    /// the terminal's image-only Ctrl+Shift+V, and a single absolute
    /// image path is a file drop. `true` consumed the paste.
    pub(super) fn try_image_paste_bridge(&mut self, text: &[u8]) -> bool {
        if self.sync_core_drift() || self.image_read_replay {
            return false;
        }
        let Some(target) = self.clipboard_image_target() else {
            return false;
        };
        if !self.image_bridge_applies(target.terminal()) {
            return false;
        }
        if text.is_empty() {
            let reader = Arc::clone(&self.image_paste_reader);
            self.start_image_read(target, UiEvent::Paste(text.to_vec()), move || reader())
        } else {
            let Ok(text) = std::str::from_utf8(text) else {
                return false;
            };
            let Some((path, extension)) = crate::clipdrop::image_path_from_paste(text) else {
                return false;
            };
            let reader = Arc::clone(&self.image_drop_reader);
            self.start_image_read(
                target,
                UiEvent::Paste(text.as_bytes().to_vec()),
                move || reader(&path, extension),
            )
        }
    }

    fn capture_image_target(&self, target: ImagePasteTarget) -> CapturedImageTarget {
        let created_ms = self.live_image_target_created_ms(&target);
        CapturedImageTarget {
            target,
            core_id: self.view.core.as_ref().map(|c| c.id.clone()),
            created_ms,
        }
    }

    fn live_image_target_created_ms(&self, target: &ImagePasteTarget) -> Option<u64> {
        match target {
            ImagePasteTarget::Pane(terminal) => {
                self.view.inventory.get(terminal).map(|t| t.created_ms)
            }
            ImagePasteTarget::Popup(terminal) => self
                .popup
                .as_ref()
                .filter(|popup| popup.terminal == *terminal)
                .map(|popup| popup.created_ms)
                .or_else(|| self.view.inventory.get(terminal).map(|t| t.created_ms)),
        }
    }

    /// Reads run on a blocking worker, never on the loop: the gesture
    /// that started the read heads `held`, terminal input queues behind
    /// it in order, and the done channel returns the result by `seq`.
    /// One read at a time — a second gesture waits in `held`.
    fn start_image_read(
        &mut self,
        target: ImagePasteTarget,
        trigger: UiEvent,
        work: impl FnOnce() -> crate::clipboard::ClipboardRead + Send + 'static,
    ) -> bool {
        if let Some(read) = self.image_read.as_mut() {
            read.held.push_back(trigger);
            return true;
        }
        let captured = self.capture_image_target(target);
        self.image_read_seq = self.image_read_seq.wrapping_add(1);
        let seq = self.image_read_seq;
        let done = self.image_read_done_tx.clone();
        self.image_read_task = Some(tokio::task::spawn_blocking(move || {
            let read = work();
            let _ = done.blocking_send(ImageReadDone { seq, read });
        }));
        self.image_read = Some(ImageRead {
            seq,
            captured,
            deadline: Instant::now() + self.image_read_hold,
            held: std::collections::VecDeque::from([trigger]),
        });
        true
    }

    /// A worker's `ImageReadDone`: matching `seq` finishes the read —
    /// anything else is a late result after the bound already resolved
    /// the gesture and lands dead.
    pub(super) fn on_image_read_done(&mut self, done: ImageReadDone) {
        if self.sync_core_drift() {
            self.image_read = None;
            self.image_read_task = None;
            return;
        }
        if self.image_read.as_ref().is_none_or(|r| r.seq != done.seq) {
            return;
        }
        let Some(read) = self.image_read.take() else {
            return;
        };
        self.image_read_task = None;
        self.finish_image_read(read, Some(done.read));
    }

    /// The hold bound: a never-returning worker resolves its gesture as
    /// a miss — the held trigger and keys replay in order and the
    /// eventual worker result lands dead on `seq`.
    pub(super) fn expire_image_read(&mut self, now: Instant) -> bool {
        if self.sync_core_drift() {
            self.image_read = None;
            self.image_read_task = None;
            return false;
        }
        if self
            .image_read
            .as_ref()
            .is_none_or(|read| now < read.deadline)
        {
            return false;
        }
        if let Some(task) = self.image_read_task.take() {
            task.abort();
        }
        let Some(read) = self.image_read.take() else {
            return false;
        };
        self.finish_image_read(read, None);
        true
    }

    /// Shared end of `on_image_read_done` and the expired bound:
    /// `Some(read)` dispatches like a live answer, `None` is the miss.
    /// A miss replays the trigger as ordinary input — `image_read_replay`
    /// keeps it from re-entering the bridge — then the held input in
    /// order. A read consumed its trigger; only the held input follows.
    fn finish_image_read(
        &mut self,
        read: ImageRead,
        result: Option<crate::clipboard::ClipboardRead>,
    ) {
        let mut held = read.held;
        let Some(trigger) = held.pop_front() else {
            return;
        };
        let consumed = match result {
            Some(result) => self.dispatch_image_read(read.captured, result),
            None => {
                self.show_notice(
                    "No image to paste",
                    "The clipboard or dropped path has no readable image",
                );
                false
            }
        };
        if !consumed {
            // The press was not consumed after all: drop its suppress
            // entry so the coming release and repeats route normally,
            // then replay it past the bridge.
            if let UiEvent::Key(key) = &trigger
                && key.input.action == hc_vt::Action::Press
            {
                self.image_paste_suppress.remove(&key.identity());
            }
            self.image_read_replay = true;
            self.on_input(trigger, self.area.0);
            self.image_read_replay = false;
        }
        // Held input replays in order — unless a replayed gesture just
        // started the next read (queue behind that) or the active pane's
        // pending input queue is backpressured (defer to the main loop so
        // `writer_task` drains instead of overflowing `PENDING_MAX_ITEMS`).
        let mut deferring = false;
        for ev in held {
            if let Some(read) = self.image_read.as_mut() {
                read.held.push_back(ev);
            } else if deferring || self.active_input_backpressured() {
                deferring = true;
                self.deferred_replay.push_back(ev);
            } else {
                self.on_input(ev, self.area.0);
            }
        }
    }

    /// Shared end of both triggers: upload an image, notice a too-large
    /// one, or explain the miss and let the gesture through when there
    /// is none — a paste that cannot work never fails silently.
    fn dispatch_image_read(
        &mut self,
        captured: CapturedImageTarget,
        read: crate::clipboard::ClipboardRead,
    ) -> bool {
        match read {
            crate::clipboard::ClipboardRead::Image(image) => {
                self.submit_image_upload(captured, image);
                true
            }
            crate::clipboard::ClipboardRead::TooLarge => {
                self.image_too_large_notice();
                true
            }
            crate::clipboard::ClipboardRead::Unavailable(reason) => {
                self.show_notice("Image paste unavailable", reason);
                false
            }
            crate::clipboard::ClipboardRead::None => {
                self.show_notice(
                    "No image to paste",
                    "The clipboard or dropped path has no readable image",
                );
                false
            }
        }
    }

    fn image_too_large_notice(&mut self) {
        self.show_notice(
            "Image too large",
            "The clipboard image exceeds the core's 8 MB upload limit",
        );
    }

    /// The upload through the operations store, off the UI path: one
    /// `terminal.put` by default, or acknowledged pieces when the core
    /// offers `put_chunks` and this image crosses an SSH link to a
    /// terminal on that core. Over the core's 8 MB bound the key is
    /// consumed with a notice — like the reference's oversized-payload
    /// drop.
    fn submit_image_upload(
        &mut self,
        captured: CapturedImageTarget,
        image: crate::clipboard::ClipboardImage,
    ) {
        if image.bytes.len() > crate::clipboard::MAX_CLIPBOARD_IMAGE_BYTES {
            self.image_too_large_notice();
            return;
        }
        let current_core = self.view.core.as_ref().map(|c| c.id.as_str());
        if current_core != captured.core_id.as_deref() {
            self.show_notice(
                "Image paste unavailable",
                "The connected core changed while reading the image",
            );
            return;
        }
        let live_created_ms = self.live_image_target_created_ms(&captured.target);
        let Some(created_ms) = captured
            .created_ms
            .filter(|&expected| live_created_ms == Some(expected))
        else {
            self.show_notice(
                "Image paste unavailable",
                "The terminal is no longer running",
            );
            return;
        };
        let terminal = captured.target.terminal().to_owned();
        let name = format!(
            "clipboard-{}.{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            image.extension
        );
        // `terminal.put_begin` only takes a terminal on the connecting
        // core, and pieces only pay off across the SSH link this client
        // itself crosses. Both must hold for the pieces path, and the
        // handshake must have advertised it.
        let pieces = (self.image_paste_remote || self.image_paste_over_ssh)
            && !terminal.contains('/')
            && self
                .view
                .features
                .iter()
                .any(|feature| feature == hc_proto::hello::feature::PUT_CHUNKS);
        if let Some(id) = self.try_submit_action(crate::operations::Action::PutImage {
            terminal,
            created_ms,
            name,
            bytes: image.bytes,
            pieces,
        }) {
            self.pending_image_targets.insert(id, captured.target);
        }
    }

    /// The `terminal.put` result: paste the written path through the
    /// normal pane paste — bracketed only when the program asked —
    /// unless the target kind, address, or terminal incarnation (`created_ms`)
    /// changed while the upload ran, in which case the path surfaces as a
    /// notice instead of typing into the wrong pane or replacement process.
    pub(super) fn on_image_put(
        &mut self,
        expected_target: Option<ImagePasteTarget>,
        terminal: &str,
        created_ms: u64,
        path: &str,
    ) {
        match (expected_target, self.clipboard_image_target()) {
            (Some(ImagePasteTarget::Pane(expected)), Some(ImagePasteTarget::Pane(current)))
                if expected == terminal
                    && current == terminal
                    && self
                        .view
                        .inventory
                        .get(terminal)
                        .is_some_and(|t| t.created_ms == created_ms) =>
            {
                self.reset_displayed_scroll();
                self.pane.paste(path.as_bytes());
            }
            (Some(ImagePasteTarget::Popup(expected)), Some(ImagePasteTarget::Popup(current)))
                if expected == terminal && current == terminal =>
            {
                if let Some(popup) = self.popup.as_mut().filter(|popup| {
                    popup.created_ms == created_ms
                        && self
                            .view
                            .inventory
                            .get(terminal)
                            .is_none_or(|t| t.created_ms == created_ms)
                }) {
                    popup.pane.paste(path.as_bytes());
                } else {
                    self.show_notice("Image uploaded", path);
                }
            }
            _ => self.show_notice("Image uploaded", path),
        }
    }
}
