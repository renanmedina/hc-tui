use super::*;

fn split() -> SyncOutput {
    SyncOutput::default()
}

/// One frame written in pieces: only the reset releases it, and the
/// released bytes are the whole frame in wire order.
#[test]
fn a_frame_in_pieces_is_released_at_the_reset() {
    let mut sync = split();
    let now = Instant::now();
    assert_eq!(
        sync.push(b"\x1b[?2026h\x1b[H\x1b[2J", now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2026h"
    );
    assert!(sync.holding());
    assert!(
        sync.push(b"half the rows", now, SYNC_OUTPUT_MAX_HELD)
            .is_empty()
    );
    assert!(
        sync.push(b" the rest", now, SYNC_OUTPUT_MAX_HELD)
            .is_empty()
    );
    assert_eq!(
        sync.push(b"\x1b[?2026l", now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[H\x1b[2Jhalf the rows the rest\x1b[?2026l"
    );
    assert!(!sync.holding());
}

/// `2026l` then the next frame's `2026h` in one chunk: the complete
/// first frame is fed, and the second one starts holding.
#[test]
fn two_frames_in_one_chunk_feed_through_the_first_reset() {
    let mut sync = split();
    let now = Instant::now();
    let chunk = b"\x1b[?2026hfirst\x1b[?2026l\x1b[?2026hsecond";
    assert_eq!(
        sync.push(chunk, now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2026hfirst\x1b[?2026l\x1b[?2026h"
    );
    assert!(sync.holding());
    assert_eq!(
        sync.push(b"\x1b[?2026l", now, SYNC_OUTPUT_MAX_HELD),
        b"second\x1b[?2026l"
    );
}

/// A marker split across chunks is bridged, never fed early and never
/// mistaken for something else.
#[test]
fn a_marker_split_across_chunks_is_bridged() {
    let mut sync = split();
    let now = Instant::now();
    assert_eq!(
        sync.push(b"\x1b[?2026hframe\x1b[?20", now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2026h"
    );
    assert!(sync.holding());
    assert_eq!(
        sync.push(b"26l", now, SYNC_OUTPUT_MAX_HELD),
        b"frame\x1b[?2026l"
    );
    assert!(!sync.holding());
}

/// The chunk boundary can fall exactly after the whole 7-byte prefix:
/// the next chunk's `l` must still close the frame, and the `ESC` must
/// not have been fed alone.
#[test]
fn a_split_after_the_whole_prefix_still_closes_the_frame() {
    let mut sync = split();
    let now = Instant::now();
    assert_eq!(
        sync.push(b"\x1b[?2026hframe\x1b[?2026", now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2026h"
    );
    assert_eq!(
        sync.push(b"l", now, SYNC_OUTPUT_MAX_HELD),
        b"frame\x1b[?2026l"
    );
    assert!(!sync.holding());
}

/// A partial prefix that turns out to be another sequence is fed as
/// soon as it is resolved — not swallowed as a marker.
#[test]
fn a_partial_prefix_that_is_not_a_marker_is_fed() {
    let mut sync = split();
    let now = Instant::now();
    assert_eq!(
        sync.push(b"text\x1b[?20", now, SYNC_OUTPUT_MAX_HELD),
        b"text"
    );
    assert_eq!(
        sync.push(b"04hmore", now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2004hmore"
    );
    assert!(!sync.holding());
}

/// A reset with no frame open is just bytes; a repeated set does not
/// restart the hold.
#[test]
fn a_reset_without_a_frame_and_a_repeated_set_are_harmless() {
    let mut sync = split();
    let now = Instant::now();
    assert_eq!(
        sync.push(b"a\x1b[?2026lb", now, SYNC_OUTPUT_MAX_HELD),
        b"a\x1b[?2026lb"
    );
    assert_eq!(
        sync.push(b"\x1b[?2026hone\x1b[?2026h", now, SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2026h"
    );
    let due = sync.wake().expect("the first set armed the clock");
    let later = now + Duration::from_millis(500);
    assert_eq!(
        sync.push(b"two\x1b[?2026h", later, SYNC_OUTPUT_MAX_HELD),
        b""
    );
    assert_eq!(
        sync.wake(),
        Some(due),
        "repeated begin must not move deadline"
    );
    assert_eq!(
        sync.push(b"three\x1b[?2026l", later, SYNC_OUTPUT_MAX_HELD),
        b"one\x1b[?2026htwo\x1b[?2026hthree\x1b[?2026l"
    );
    assert!(!sync.holding());
}

/// A frame that never resets is released at the timeout, and the
/// clock is `SYNC_OUTPUT_TIMEOUT` from the set.
#[test]
fn the_timeout_releases_a_frame_that_never_resets() {
    let mut sync = split();
    let now = Instant::now();
    sync.push(b"\x1b[?2026hstuck", now, SYNC_OUTPUT_MAX_HELD);
    let due = sync.wake().expect("a hold arms the clock");
    assert_eq!(due, now + SYNC_OUTPUT_TIMEOUT);
    assert_eq!(due, now + Duration::from_secs(1));
    assert!(sync.release(due - Duration::from_millis(1)).is_none());
    assert_eq!(sync.release(due), Some(b"stuck".to_vec()));
    assert!(!sync.holding());
    assert!(sync.release(due).is_none());
}

/// A frame past the byte cap is fed at once, so a hostile program
/// cannot grow the client's memory with one open frame.
#[test]
fn a_frame_past_the_byte_cap_is_fed_immediately() {
    let mut sync = split();
    let now = Instant::now();
    sync.push(b"\x1b[?2026h", now, SYNC_OUTPUT_MAX_HELD);
    let big = vec![b'x'; SYNC_OUTPUT_MAX_HELD];
    assert_eq!(
        sync.push(&big, now, SYNC_OUTPUT_MAX_HELD).len(),
        SYNC_OUTPUT_MAX_HELD
    );
    assert!(!sync.holding());
}

/// Opening marker plus an oversized body in one chunk must enforce the
/// cap immediately rather than waiting for a second chunk.
#[test]
fn a_single_oversized_open_chunk_is_fed_immediately() {
    let mut sync = split();
    let now = Instant::now();
    let mut chunk = b"\x1b[?2026h".to_vec();
    chunk.resize(8 + SYNC_OUTPUT_MAX_HELD, b'a');
    assert_eq!(
        sync.push(&chunk, now, SYNC_OUTPUT_MAX_HELD).len(),
        chunk.len()
    );
    assert!(!sync.holding());
}

/// A closing marker in the chunk that crosses the byte cap closes
/// cleanly instead of triggering an overflow flush.
#[test]
fn a_closing_marker_is_recognized_before_overflow() {
    let mut sync = split();
    let now = Instant::now();
    sync.push(b"\x1b[?2026h", now, SYNC_OUTPUT_MAX_HELD);
    let mut chunk = vec![b'a'; SYNC_OUTPUT_MAX_HELD];
    chunk.extend_from_slice(b"\x1b[?2026l\x1b[?2026hnext");
    let ready = sync.push(&chunk, now, SYNC_OUTPUT_MAX_HELD);
    assert_eq!(ready.len(), SYNC_OUTPUT_MAX_HELD + 16);
    assert!(sync.holding(), "next frame should stay held");
    assert_eq!(
        sync.push(b"\x1b[?2026l", now, SYNC_OUTPUT_MAX_HELD),
        b"next\x1b[?2026l"
    );
}

/// Chunked multi-megabyte graphics frames scan linearly in total bytes,
/// never quadratically from index 0.
#[test]
fn large_chunked_graphics_frame_scans_linearly() {
    let mut sync = split();
    let now = Instant::now();
    let chunk_size = 8 * 1024;
    let chunks = 512; // 4 MiB total
    let body_chunk = vec![b'A'; chunk_size];
    assert_eq!(
        sync.push(b"\x1b[?2026h", now, GRAPHICS_SYNC_OUTPUT_MAX_HELD),
        b"\x1b[?2026h"
    );
    for _ in 0..chunks {
        assert!(
            sync.push(&body_chunk, now, GRAPHICS_SYNC_OUTPUT_MAX_HELD)
                .is_empty()
        );
    }
    assert!(sync.holding());
    let released = sync.push(b"\x1b[?2026l", now, GRAPHICS_SYNC_OUTPUT_MAX_HELD);
    assert_eq!(released.len(), chunks * chunk_size + MARKER_LEN);
    assert!(!sync.holding());
    let total = chunks * chunk_size + 2 * MARKER_LEN;
    let max_expected = total + (chunks + 2) * PREFIX.len();
    assert!(
        sync.scanned_bytes() <= max_expected,
        "scanned {} bytes for {total}-byte frame (limit {max_expected})",
        sync.scanned_bytes()
    );
}

/// Every possible byte split of both markers bridges cleanly.
#[test]
fn every_marker_split_boundary_bridges_cleanly() {
    for split_at in 1..MARKER_LEN {
        let mut sync = split();
        let now = Instant::now();
        let begin = b"\x1b[?2026h";
        let end = b"\x1b[?2026l";
        let mut first = b"pre".to_vec();
        first.extend_from_slice(&begin[..split_at]);
        assert_eq!(sync.push(&first, now, SYNC_OUTPUT_MAX_HELD), b"pre");
        let mut second = begin[split_at..].to_vec();
        second.extend_from_slice(b"body");
        second.extend_from_slice(&end[..split_at]);
        assert_eq!(sync.push(&second, now, SYNC_OUTPUT_MAX_HELD), begin);
        assert!(sync.holding());
        assert_eq!(
            sync.push(&end[split_at..], now, SYNC_OUTPUT_MAX_HELD),
            b"body\x1b[?2026l"
        );
        assert!(!sync.holding());
    }
}

#[tokio::test]
async fn observer_resize_clears_open_sync_output_and_routes_post_marker_tail_through_sync() {
    use crate::testcore;
    use hc_proto::client::{Attach, Output};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let (accept_tx, mut accept_rx) = mpsc::channel(4);
    let open: OpenAttach = Arc::new(move |params| {
        let accept_tx = accept_tx.clone();
        Box::pin(async move {
            let (core, read, write) = testcore::pair(64 * 1024);
            accept_tx.send(core).await.expect("accept");
            Attach::open(read, write, None, &params).await
        })
    });
    let mut pane = Pane::new(ev_tx, open);
    pane.want(Some(Spec {
        terminal: "t1".into(),
        role: Role::Observe,
    }));
    let mut core = tokio::time::timeout(Duration::from_secs(5), accept_rx.recv())
        .await
        .unwrap()
        .unwrap();
    core.serve_attach(testcore::attach_result(
        1,
        testcore::minimal_terminal(),
        true,
    ))
    .await;
    let now = Instant::now();
    while let Ok(ev) = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv()).await {
        let Some(ev) = ev else { break };
        pane.on_event(ev, now);
        if matches!(pane.state, State::Live(_)) {
            break;
        }
    }
    // Complete initial paint.
    pane.on_output(Output::Data(b"initial\x1b[?9001l".to_vec()), now);
    assert!(pane.is_painted());

    // Open a synchronized output frame with incomplete pre-resize bytes.
    pane.on_output(Output::Data(b"\x1b[?2026hSTALE_PRE_RESIZE".to_vec()), now);
    assert!(pane.sync_output.holding());

    // Observer resize must clear pre-resize sync_output immediately and arm Repaint.
    pane.on_output(Output::Resize { cols: 60, rows: 20 }, now);
    assert!(
        !pane.sync_output.holding(),
        "Output::Resize must clear pre-resize SyncOutput"
    );

    // Replacement repaint arrives followed in the SAME chunk by an open `?2026h`
    // live frame: the repaint lands immediately without stalling or leaking
    // STALE_PRE_RESIZE, while the post-marker live frame stays held in SyncOutput.
    pane.on_output(
        Output::Data(b"\x18\x1b[!p\x1b[H\x1b[2JRESIZED_OK\x1b[?9001l\x1b[?2026hHELD_LIVE".to_vec()),
        now,
    );
    let text = pane
        .vt()
        .unwrap()
        .frame(0)
        .unwrap()
        .rows
        .iter()
        .flat_map(|r| r.cells.iter().map(|c| c.text.as_str()))
        .collect::<String>();
    assert!(text.contains("RESIZED_OK"), "repaint landed: {text:?}");
    assert!(
        !text.contains("STALE_PRE_RESIZE"),
        "pre-resize sync bytes must not contaminate repaint: {text:?}"
    );
    assert!(
        !text.contains("HELD_LIVE"),
        "post-marker ?2026h live frame must be held by SyncOutput: {text:?}"
    );
    assert!(pane.sync_output.holding());

    // Closing `?2026l` releases the held live frame.
    pane.on_output(Output::Data(b"\x1b[?2026l".to_vec()), now);
    assert!(!pane.sync_output.holding());
    let after = pane
        .vt()
        .unwrap()
        .frame(0)
        .unwrap()
        .rows
        .iter()
        .flat_map(|r| r.cells.iter().map(|c| c.text.as_str()))
        .collect::<String>();
    assert!(
        after.contains("HELD_LIVE"),
        "released live frame: {after:?}"
    );
}

#[tokio::test]
async fn observer_resize_preserves_cursor_and_palette_from_open_sync_frame_and_drops_partial_marker()
 {
    use crate::testcore;
    use hc_proto::client::{Attach, Output};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let (accept_tx, mut accept_rx) = mpsc::channel(4);
    let open: OpenAttach = Arc::new(move |params| {
        let accept_tx = accept_tx.clone();
        Box::pin(async move {
            let (core, read, write) = testcore::pair(64 * 1024);
            accept_tx.send(core).await.expect("accept");
            Attach::open(read, write, None, &params).await
        })
    });
    let mut pane = Pane::new(ev_tx, open);
    pane.want(Some(Spec {
        terminal: "t1".into(),
        role: Role::Observe,
    }));
    let mut core = tokio::time::timeout(Duration::from_secs(5), accept_rx.recv())
        .await
        .unwrap()
        .unwrap();
    core.serve_attach(testcore::attach_result(
        1,
        testcore::minimal_terminal(),
        true,
    ))
    .await;
    let now = Instant::now();
    while let Ok(ev) = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv()).await {
        let Some(ev) = ev else { break };
        pane.on_event(ev, now);
        if matches!(pane.state, State::Live(_)) {
            break;
        }
    }
    pane.on_output(Output::Data(b"initial\x1b[?9001l".to_vec()), now);
    assert!(pane.is_painted());

    // Open a `?2026h` frame containing a bar cursor + palette color 1 change +
    // partial text + a trailing incomplete `?2026` marker prefix.
    let held = pane.on_output(
        Output::Data(b"\x1b[?2026h\x1b[5 q\x1b]4;1;#345678\x07STALE_PRE_RESIZE\x1b[?20".to_vec()),
        now,
    );
    assert!(!held, "open ?2026h frame must stay held");
    assert!(pane.sync_output.holding());

    // Observer resize settles complete held state into the VT ahead of
    // Repaint::new() without presenting an intermediate frame.
    let drew_intermediate = pane.on_output(Output::Resize { cols: 60, rows: 20 }, now);
    assert!(
        !drew_intermediate,
        "observer resize must not present an intermediate pre-repaint frame"
    );
    assert!(!pane.sync_output.holding());

    // Replacement repaint starts in chunk 1 (still Waiting -> Held), then
    // finishes at `?9001l` followed by an open live `?2026h` frame.
    assert!(
        !pane.on_output(Output::Data(b"\x18\x1b[!p\x1b[H\x1b[2J".to_vec()), now),
        "incomplete replacement paint chunk stays held"
    );
    assert!(
        pane.on_output(
            Output::Data(b"RESIZED_OK\x1b[?9001l\x1b[?2026hHELD_LIVE".to_vec()),
            now,
        ),
        "completed replacement paint presents"
    );

    let frame = pane.vt().unwrap().frame(0).unwrap();
    let text: String = frame
        .rows
        .iter()
        .flat_map(|r| r.cells.iter().map(|c| c.text.as_str()))
        .collect();
    assert!(text.contains("RESIZED_OK"), "repaint landed: {text:?}");
    assert!(
        !text.contains("STALE_PRE_RESIZE"),
        "stale pre-resize text must be cleared by replacement paint: {text:?}"
    );
    assert!(
        !text.contains("HELD_LIVE"),
        "post-?9001 ?2026h live frame must remain isolated in SyncOutput: {text:?}"
    );
    assert_eq!(
        frame.cursor.shape,
        hc_vt::CursorShape::Bar,
        "cursor shape set inside pre-resize ?2026h frame must survive DECSTR"
    );
    assert_eq!(
        frame.colors.palette[1],
        hc_vt::Rgb {
            r: 0x34,
            g: 0x56,
            b: 0x78,
        },
        "palette override set inside pre-resize ?2026h frame must survive DECSTR"
    );
    assert!(pane.sync_output.holding());
}
