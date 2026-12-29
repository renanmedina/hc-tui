use super::*;

#[test]
fn parse_file_uri_handles_fragments_colons_encoding_and_rejects_remote_hosts() {
    assert_eq!(
        parse_file_uri("file:///home/user/repo/src/store.py#L1348-L1354"),
        Some(FileLink {
            raw: "file:///home/user/repo/src/store.py#L1348-L1354".into(),
            path: "/home/user/repo/src/store.py".into(),
            line: Some(1348),
            end_line: Some(1354),
            column: None,
        })
    );
    assert_eq!(
        parse_file_uri("file://localhost/tmp/my%20doc%20%E4%B8%AD%E6%96%87.md#L53-67"),
        Some(FileLink {
            raw: "file://localhost/tmp/my%20doc%20%E4%B8%AD%E6%96%87.md#L53-67".into(),
            path: "/tmp/my doc \u{4e2d}\u{6587}.md".into(),
            line: Some(53),
            end_line: Some(67),
            column: None,
        })
    );
    assert_eq!(
        parse_file_uri("file:///tmp/app.rs:42:7"),
        Some(FileLink {
            raw: "file:///tmp/app.rs:42:7".into(),
            path: "/tmp/app.rs".into(),
            line: Some(42),
            end_line: None,
            column: Some(7),
        })
    );
    assert_eq!(parse_file_uri("file://remote-host/etc/passwd"), None);
    assert_eq!(parse_file_uri("file:///tmp/bad%00null.txt"), None);
    assert_eq!(parse_file_uri("file:///tmp/bad%zz.txt"), None);
    assert_eq!(parse_file_uri("file:///"), None);
    assert_eq!(parse_file_uri("javascript:alert(1)"), None);

    // Single-slash `file:/` and Codex `sandbox:/` URIs resolve as absolute paths.
    assert_eq!(
        parse_file_uri("sandbox:/mnt/data/sample.jpg"),
        Some(FileLink {
            raw: "sandbox:/mnt/data/sample.jpg".into(),
            path: "/mnt/data/sample.jpg".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        parse_file_uri("file:///home/alice/repo/sandbox:/home/alice/repo/art.png"),
        Some(FileLink {
            raw: "file:///home/alice/repo/sandbox:/home/alice/repo/art.png".into(),
            path: "/home/alice/repo/art.png".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        parse_plain_file_token("sandbox:/home/alice/shot.png"),
        Some(FileLink {
            raw: "sandbox:/home/alice/shot.png".into(),
            path: "/home/alice/shot.png".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(parse_plain_file_token("data:image/png;base64,AAA"), None);
    assert_eq!(parse_plain_file_token("vscode:ext/foo.png"), None);
    assert_eq!(
        parse_plain_file_token("screenshot.png").map(|l| l.path),
        Some("screenshot.png".into())
    );
    assert!(is_image_path("/tmp/photo.JPG"));
    assert!(is_image_path("diagram.webp"));
    assert!(is_image_path("favicon.ico"));
    assert!(is_image_path("scan.TIFF"));
    assert!(is_image_path("texture.tga"));
    assert!(is_image_path("sprite.qoi"));
    assert!(is_image_path("frame.ppm"));
    assert!(!is_image_path("src/main.rs"));
    assert_eq!(
        parse_plain_file_token("favicon.ico").map(|l| l.path),
        Some("favicon.ico".into())
    );
    assert_eq!(
        parse_plain_file_token("texture.tga").map(|l| l.path),
        Some("texture.tga".into())
    );
}

#[test]
fn plain_text_file_paths_extract_ranges_columns_and_ignore_non_paths() {
    let line = "see (src/services/registry_store.py:1348-1354) and ~/work/docs/SKILL.md:1-18.";
    let first_start = line.find("src/services").unwrap();
    assert_eq!(
        file_link_at_byte(line, first_start + 5),
        Some(FileLink {
            raw: "src/services/registry_store.py:1348-1354".into(),
            path: "src/services/registry_store.py".into(),
            line: Some(1348),
            end_line: Some(1354),
            column: None,
        })
    );
    let second_start = line.find("~/work").unwrap();
    assert_eq!(
        file_link_at_byte(line, second_start + 10),
        Some(FileLink {
            raw: "~/work/docs/SKILL.md:1-18".into(),
            path: "~/work/docs/SKILL.md".into(),
            line: Some(1),
            end_line: Some(18),
            column: None,
        })
    );

    // Full-width CJK punctuation around a path.
    let cjk = "\u{53c2}\u{8003}\u{ff08}crates/hc-tui/src/lib.rs:42:7\u{ff09}\u{3002}";
    let cjk_pos = cjk.find("crates/").unwrap() + 4;
    assert_eq!(
        file_link_at_byte(cjk, cjk_pos),
        Some(FileLink {
            raw: "crates/hc-tui/src/lib.rs:42:7".into(),
            path: "crates/hc-tui/src/lib.rs".into(),
            line: Some(42),
            end_line: None,
            column: Some(7),
        })
    );

    // Compiler output with trailing colon.
    let diag = "error at src/main.rs:12:3: expected semicolon";
    let diag_pos = diag.find("src/main.rs").unwrap() + 2;
    assert_eq!(
        file_link_at_byte(diag, diag_pos),
        Some(FileLink {
            raw: "src/main.rs:12:3".into(),
            path: "src/main.rs".into(),
            line: Some(12),
            end_line: None,
            column: Some(3),
        })
    );

    // Non-paths must not trigger file preview.
    for non_path in [
        "v0.1.41",
        "12/31",
        "2026/12/17",
        "github.com",
        "user@example.com",
        "git@github.com:org/repo.git",
        "12:30",
        "hello",
    ] {
        assert_eq!(
            file_link_at_byte(non_path, 1),
            None,
            "unexpected match for {non_path:?}"
        );
    }
}

#[test]
fn resolve_pane_link_prefers_osc8_and_handles_wrapped_lines() {
    let mut vt = hc_vt::Vt::new(24, 6, 1024);
    vt.feed(b"\x1b]8;;file:///work/docs/SKILL.md#L53-L67\x1b\\#L53-L67\x1b]8;;\x1b\\\r\n");
    vt.feed(b"see ~/projects/demo/src/long_module_name.rs:10-20 ok\r\n");
    vt.feed(b"\x1b]8;;javascript:alert(1)\x1b\\src/safe.rs:1\x1b]8;;\x1b\\");

    // Row 0: OSC 8 `file://` URI with short `#L53-L67` anchor text.
    assert_eq!(
        resolve_pane_link(&vt, 2, 0),
        Some(ResolvedLink::File(FileLink {
            raw: "file:///work/docs/SKILL.md#L53-L67".into(),
            path: "/work/docs/SKILL.md".into(),
            line: Some(53),
            end_line: Some(67),
            column: None,
        }))
    );

    // Row 1..3: wrapped plain-text path clicked on continuation row 2.
    assert_eq!(
        resolve_pane_link(&vt, 4, 2),
        Some(ResolvedLink::File(FileLink {
            raw: "~/projects/demo/src/long_module_name.rs:10-20".into(),
            path: "~/projects/demo/src/long_module_name.rs".into(),
            line: Some(10),
            end_line: Some(20),
            column: None,
        }))
    );

    // Explicit unsafe OSC 8 scheme does not fall back to plain text underneath.
    assert_eq!(resolve_pane_link(&vt, 2, 4), None);

    // OSC 8 `file://` URI without `#L` inherits line/range from visible label.
    let mut vt2 = hc_vt::Vt::new(40, 4, 1024);
    vt2.feed(b"\x1b]8;;file:///work/docs/SKILL.md\x1b\\#L53-L67\x1b]8;;\x1b\\\r\n");
    vt2.feed(b"\x1b]8;;file:///work/src/app.py\x1b\\src/app.py:10-20\x1b]8;;\x1b\\");
    assert_eq!(
        resolve_pane_link(&vt2, 2, 0),
        Some(ResolvedLink::File(FileLink {
            raw: "file:///work/docs/SKILL.md".into(),
            path: "/work/docs/SKILL.md".into(),
            line: Some(53),
            end_line: Some(67),
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt2, 4, 1),
        Some(ResolvedLink::File(FileLink {
            raw: "file:///work/src/app.py".into(),
            path: "/work/src/app.py".into(),
            line: Some(10),
            end_line: Some(20),
            column: None,
        }))
    );
}

#[test]
fn resolve_path_expands_tilde_env_and_normalizes_dot_segments() {
    assert_eq!(
        resolve_path(
            "~/docs/../notes/readme.md",
            Some("/work"),
            Some("/home/alice")
        ),
        "/home/alice/notes/readme.md"
    );
    assert_eq!(
        resolve_path("src/./lib.rs", Some("/work/repo"), Some("/home/alice")),
        "/work/repo/src/lib.rs"
    );
    assert_eq!(
        resolve_path("$PWD/Cargo.toml", Some("/work/repo"), Some("/home/alice")),
        "/work/repo/Cargo.toml"
    );
    assert_eq!(
        resolve_path("$HOME/.config/herdr/config.toml", None, Some("/home/alice")),
        "/home/alice/.config/herdr/config.toml"
    );
    assert_eq!(
        display_path_with_home("/home/alice/repo/main.rs", Some("/home/alice")),
        "~/repo/main.rs"
    );
}

#[test]
fn expand_opener_argv_substitutes_all_placeholders() {
    let tpl = vec![
        "code".into(),
        "--remote".into(),
        "ssh-remote+{machine}".into(),
        "--goto".into(),
        "{path}:{line}:{col}".into(),
    ];
    assert!(opener_supports_remote(&tpl));
    assert_eq!(
        expand_opener_argv(
            &tpl,
            "/srv/app.py",
            Some(42),
            Some(50),
            Some(7),
            Some("node1")
        ),
        Some(vec![
            "code".into(),
            "--remote".into(),
            "ssh-remote+node1".into(),
            "--goto".into(),
            "/srv/app.py:42:7".into(),
        ])
    );
    assert!(!opener_supports_remote(&["code".into(), "{path}".into()]));
}

#[test]
fn detects_audio_paths_and_bare_filenames() {
    assert!(is_audio_path("track.mp3"));
    assert!(is_audio_path("layer2.mp2"));
    assert!(is_audio_path("/tmp/voice_note.WAV"));
    assert!(is_audio_path("assets/theme.ogg"));
    assert!(is_audio_path("assets/theme.oga"));
    assert!(is_audio_path("music/mix.flac"));
    assert!(is_audio_path("bgm/cue.m4a"));
    assert!(is_audio_path("bgm/raw.AAC"));
    assert!(is_audio_path("sfx/hit.aiff"));
    assert!(is_audio_path("sfx/hit.aif"));
    assert!(is_audio_path("sfx/hit.caf"));
    assert!(is_audio_path("sfx/stream.mka"));
    assert!(is_audio_path("sfx/clip.webm"));
    assert!(!is_audio_path(".mp3"));
    assert!(!is_audio_path("photo.png"));
    assert!(!is_audio_path("notes.txt"));

    let bare = parse_plain_file_token("alert.wav").expect("bare wav");
    assert_eq!(bare.path, "alert.wav");
    let mp3 = parse_plain_file_token("cue.mp3").expect("bare mp3");
    assert_eq!(mp3.path, "cue.mp3");
    let m4a = parse_plain_file_token("theme.m4a").expect("bare m4a");
    assert_eq!(m4a.path, "theme.m4a");
    let webm = parse_plain_file_token("clip.webm").expect("bare webm");
    assert_eq!(webm.path, "clip.webm");
}

#[test]
fn detects_html_paths_bare_names_and_sandbox_html_links() {
    assert!(is_html_path("report.html"));
    assert!(is_html_path("/mnt/data/INDEX.HTM"));
    assert!(!is_html_path(".html"));
    assert!(!is_html_path("notes.txt"));
    assert!(!is_html_path("shot.png"));

    let line = "see review report (sandbox:/mnt/data/review-1221.html) now";
    let pos = line.find("sandbox:").unwrap() + 12;
    assert_eq!(
        file_link_at_byte(line, pos),
        Some(FileLink {
            raw: "sandbox:/mnt/data/review-1221.html".into(),
            path: "/mnt/data/review-1221.html".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        parse_plain_file_token("report.html").map(|l| l.path),
        Some("report.html".into())
    );
    assert_eq!(
        parse_plain_file_token("index.htm").map(|l| l.path),
        Some("index.htm".into())
    );
}

#[test]
fn unwraps_tool_call_markdown_and_flag_wrappers_while_keeping_path_parens() {
    // Tool call wrapper like `Read(~/.cache/demo/preview_01.png)`.
    let read_line = "● Read(~/.cache/demo/session/preview_01.png) (ctrl+o to expand)";
    let read_pos = read_line.find("preview_01").unwrap();
    assert_eq!(
        file_link_at_byte(read_line, read_pos),
        Some(FileLink {
            raw: "~/.cache/demo/session/preview_01.png".into(),
            path: "~/.cache/demo/session/preview_01.png".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    // Clicking the tool verb `Read` itself does not fabricate `cwd/Read(...)`.
    assert_eq!(
        file_link_at_byte(read_line, read_line.find("Read").unwrap()),
        None
    );

    // Multi-argument tool call where a comma or space ends the token before `)`.
    let multi_arg = "Read(~/dir/shot_(1).png, limit=50) and Bash(./scripts/build.sh --release)";
    assert_eq!(
        file_link_at_byte(multi_arg, multi_arg.find("shot_").unwrap()),
        Some(FileLink {
            raw: "~/dir/shot_(1).png".into(),
            path: "~/dir/shot_(1).png".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        file_link_at_byte(multi_arg, multi_arg.find("Read").unwrap()),
        None
    );
    assert_eq!(
        file_link_at_byte(multi_arg, multi_arg.find("build.sh").unwrap()),
        Some(FileLink {
            raw: "./scripts/build.sh".into(),
            path: "./scripts/build.sh".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );

    // Tool call with line range, outer parens, and inner balanced parentheses in filename.
    let edit_line = "(Edit(~/dir/shot_(1).png)) and Read(src/main.rs:10-20).";
    assert_eq!(
        file_link_at_byte(edit_line, edit_line.find("shot_").unwrap()),
        Some(FileLink {
            raw: "~/dir/shot_(1).png".into(),
            path: "~/dir/shot_(1).png".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        file_link_at_byte(edit_line, edit_line.find("src/main.rs").unwrap()),
        Some(FileLink {
            raw: "src/main.rs:10-20".into(),
            path: "src/main.rs".into(),
            line: Some(10),
            end_line: Some(20),
            column: None,
        })
    );

    // Markdown inline link `[src/label.png](~/.cache/shot.png)` and image `![a/b](...)`.
    let md_line = "see [src/label.png](~/.cache/shot.png) and ![a/b](~/.cache/fig.webp).";
    assert_eq!(
        file_link_at_byte(md_line, md_line.find("shot.png").unwrap()),
        Some(FileLink {
            raw: "~/.cache/shot.png".into(),
            path: "~/.cache/shot.png".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        file_link_at_byte(md_line, md_line.find("fig.webp").unwrap()),
        Some(FileLink {
            raw: "~/.cache/fig.webp".into(),
            path: "~/.cache/fig.webp".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );

    // `--flag=path` and `key=path` forms.
    let flag_line = "run --config=~/.config/herdr/config.toml file=src/lib.rs:42";
    assert_eq!(
        file_link_at_byte(flag_line, flag_line.find("config.toml").unwrap()),
        Some(FileLink {
            raw: "~/.config/herdr/config.toml".into(),
            path: "~/.config/herdr/config.toml".into(),
            line: None,
            end_line: None,
            column: None,
        })
    );
    assert_eq!(
        file_link_at_byte(flag_line, flag_line.find("src/lib.rs").unwrap()),
        Some(FileLink {
            raw: "src/lib.rs:42".into(),
            path: "src/lib.rs".into(),
            line: Some(42),
            end_line: None,
            column: None,
        })
    );

    // Balanced parentheses/brackets inside real path segments stay intact.
    for path in [
        "app/(dashboard)/page.tsx",
        "pages/[id]/index.tsx",
        "photos/shot_(1).png",
        "dir/a=b/report.png",
    ] {
        let line = format!("open {path} now");
        let pos = line.find(path).unwrap() + path.len() / 2;
        assert_eq!(
            file_link_at_byte(&line, pos).map(|l| l.path),
            Some(path.into()),
            "path damaged: {path}"
        );
    }
}

#[test]
fn resolve_pane_link_stitches_tui_hard_wrapped_sandbox_paths_and_urls() {
    // Exact Codex CLI hard-wrapped layout: explicit `\r\n` + 2-space continuation
    // indent splitting `(sandbox:/mnt/data/skill187/fastview-14-390.png)` and
    // two sibling links across four viewport rows.
    let mut vt = hc_vt::Vt::new(66, 8, 1024);
    vt.feed(
        concat!(
            "\u{624b}\u{673a}\u{7aef}\u{54cd}\u{5e94} (sandbox:/mnt/data/skill187/\r\n",
            "  fastview-14-390.png) \u{00b7} \u{672c}\u{4eba}\u{68c0}\u{5b9a} (sandbox:/mnt/data/skill187/\r\n",
            "  own-14-390.png) \u{00b7} \u{7535}\u{8111}\u{7aef}\u{54cd}\u{5e94} (sandbox:/mnt/data/skill187/\r\n",
            "  team-14-1280.png)\r\n",
        )
        .as_bytes(),
    );

    // Click first half on row 0 (`skill187/`) and second half on row 1 (`fastview-14-390.png`).
    for (col, row) in [(32, 0), (6, 1)] {
        assert_eq!(
            resolve_pane_link(&vt, col, row),
            Some(ResolvedLink::File(FileLink {
                raw: "sandbox:/mnt/data/skill187/fastview-14-390.png".into(),
                path: "/mnt/data/skill187/fastview-14-390.png".into(),
                line: None,
                end_line: None,
                column: None,
            })),
            "failed at ({col}, {row})"
        );
    }
    // Second and third links stitched on both halves.
    assert_eq!(
        resolve_pane_link(&vt, 46, 1),
        Some(ResolvedLink::File(FileLink {
            raw: "sandbox:/mnt/data/skill187/own-14-390.png".into(),
            path: "/mnt/data/skill187/own-14-390.png".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt, 6, 2),
        Some(ResolvedLink::File(FileLink {
            raw: "sandbox:/mnt/data/skill187/own-14-390.png".into(),
            path: "/mnt/data/skill187/own-14-390.png".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt, 44, 2),
        Some(ResolvedLink::File(FileLink {
            raw: "sandbox:/mnt/data/skill187/team-14-1280.png".into(),
            path: "/mnt/data/skill187/team-14-1280.png".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt, 8, 3),
        Some(ResolvedLink::File(FileLink {
            raw: "sandbox:/mnt/data/skill187/team-14-1280.png".into(),
            path: "/mnt/data/skill187/team-14-1280.png".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );

    // 3-line hard-wrapped path + hard-wrapped HTTPS URL.
    let mut vt3 = hc_vt::Vt::new(40, 8, 1024);
    vt3.feed(
        concat!(
            "audio (/home/alice/projects/long-dir-\r\n",
            "  part-two/audio_clips/\r\n",
            "  theme_track_01.m4a) done\r\n",
            "link https://github.com/followcat/\r\n",
            "  hc-tui/issues/187 ok\r\n",
        )
        .as_bytes(),
    );
    for (col, row) in [(20, 0), (8, 1), (8, 2)] {
        assert_eq!(
            resolve_pane_link(&vt3, col, row),
            Some(ResolvedLink::File(FileLink {
                raw: "/home/alice/projects/long-dir-part-two/audio_clips/theme_track_01.m4a".into(),
                path: "/home/alice/projects/long-dir-part-two/audio_clips/theme_track_01.m4a"
                    .into(),
                line: None,
                end_line: None,
                column: None,
            })),
            "3-line path failed at ({col}, {row})"
        );
    }
    for (col, row) in [(12, 3), (6, 4)] {
        assert_eq!(
            resolve_pane_link(&vt3, col, row),
            Some(ResolvedLink::Web(
                "https://github.com/followcat/hc-tui/issues/187".into()
            )),
            "wrapped URL failed at ({col}, {row})"
        );
    }

    // Hard column-edge mid-word wrap (flush at col 40 of 40) stitches cleanly,
    // while a completed filename near the margin followed by prose does NOT.
    let mut vt4 = hc_vt::Vt::new(40, 8, 1024);
    vt4.feed(
        concat!(
            "see /home/alice/projects/arkham-handoff/\r\n",
            "s128_bgm_v2_combat_01.m4a\r\n",
            "saved /home/alice/projects/demo/docs.png\r\n",
            "successfully after tests.\r\n",
            "/tmp/one.png\r\n",
            "/tmp/two.png\r\n",
            "sandbox:/mnt/data/skill187/\r\n",
        )
        .as_bytes(),
    );
    assert_eq!(
        resolve_pane_link(&vt4, 10, 1),
        Some(ResolvedLink::File(FileLink {
            raw: "/home/alice/projects/arkham-handoff/s128_bgm_v2_combat_01.m4a".into(),
            path: "/home/alice/projects/arkham-handoff/s128_bgm_v2_combat_01.m4a".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt4, 20, 2),
        Some(ResolvedLink::File(FileLink {
            raw: "/home/alice/projects/demo/docs.png".into(),
            path: "/home/alice/projects/demo/docs.png".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(resolve_pane_link(&vt4, 4, 3), None);
    // Separate lines in a list never stitch together.
    assert_eq!(
        resolve_pane_link(&vt4, 4, 4).map(|l| match l {
            ResolvedLink::File(f) => f.path,
            ResolvedLink::Web(u) => u,
        }),
        Some("/tmp/one.png".into())
    );
    assert_eq!(
        resolve_pane_link(&vt4, 4, 5).map(|l| match l {
            ResolvedLink::File(f) => f.path,
            ResolvedLink::Web(u) => u,
        }),
        Some("/tmp/two.png".into())
    );
    // Standalone directory URI with trailing `/` is not treated as a regular file.
    assert_eq!(resolve_pane_link(&vt4, 10, 6), None);
    assert_eq!(parse_file_uri("sandbox:/mnt/data/skill187/"), None);
}

#[test]
fn hard_wrap_stitching_preserves_complete_urls_independent_paths_and_uri_scheme_breaks() {
    // 1. Complete URL flush at column 40 followed by ordinary prose must NOT stitch.
    let mut vt_url = hc_vt::Vt::new(40, 10, 1024);
    vt_url.feed(
        concat!(
            "                 https://example.org/api\r\n",
            "Next steps\r\n",
            "                 https://example.org/api\r\n",
            "?page=2&sort=asc\r\n",
            "saved /home/alice/projects/demo/docs.png\r\n",
            "src/main.rs\r\n",
            "saved /home/alice/projects/demo/docs.png\r\n",
            ":42\r\n",
        )
        .as_bytes(),
    );
    assert_eq!(
        resolve_pane_link(&vt_url, 25, 0),
        Some(ResolvedLink::Web("https://example.org/api".into())),
        "complete URL at column edge must stay untouched"
    );
    assert_eq!(
        resolve_pane_link(&vt_url, 1, 1),
        None,
        "prose on next line must not resolve as part of preceding URL"
    );
    assert_eq!(
        resolve_pane_link(&vt_url, 25, 2),
        Some(ResolvedLink::Web(
            "https://example.org/api?page=2&sort=asc".into()
        )),
        "explicit query continuation at column edge still stitches"
    );
    assert_eq!(
        resolve_pane_link(&vt_url, 3, 3),
        Some(ResolvedLink::Web(
            "https://example.org/api?page=2&sort=asc".into()
        ))
    );
    // Two independent paths flush at column edge stay separate on both sides.
    assert_eq!(
        resolve_pane_link(&vt_url, 20, 4),
        Some(ResolvedLink::File(FileLink {
            raw: "/home/alice/projects/demo/docs.png".into(),
            path: "/home/alice/projects/demo/docs.png".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt_url, 4, 5),
        Some(ResolvedLink::File(FileLink {
            raw: "src/main.rs".into(),
            path: "src/main.rs".into(),
            line: None,
            end_line: None,
            column: None,
        }))
    );
    // Explicit `:42` location suffix after a flush complete path still stitches.
    assert_eq!(
        resolve_pane_link(&vt_url, 20, 6),
        Some(ResolvedLink::File(FileLink {
            raw: "/home/alice/projects/demo/docs.png:42".into(),
            path: "/home/alice/projects/demo/docs.png".into(),
            line: Some(42),
            end_line: None,
            column: None,
        }))
    );
    assert_eq!(
        resolve_pane_link(&vt_url, 1, 7),
        Some(ResolvedLink::File(FileLink {
            raw: "/home/alice/projects/demo/docs.png:42".into(),
            path: "/home/alice/projects/demo/docs.png".into(),
            line: Some(42),
            end_line: None,
            column: None,
        }))
    );

    // 2. Incomplete URI scheme boundaries (`sandbox:`, `file:`, `https:`)
    //    stitch cleanly on clicks to either side of the newline.
    let mut vt_scheme = hc_vt::Vt::new(40, 6, 1024);
    vt_scheme.feed(
        concat!(
            "see sandbox:\r\n",
            "  /mnt/data/file.png done\r\n",
            "web https:\r\n",
            "  //example.org/docs/guide ok\r\n",
        )
        .as_bytes(),
    );
    for (col, row) in [(6, 0), (8, 1)] {
        assert_eq!(
            resolve_pane_link(&vt_scheme, col, row),
            Some(ResolvedLink::File(FileLink {
                raw: "sandbox:/mnt/data/file.png".into(),
                path: "/mnt/data/file.png".into(),
                line: None,
                end_line: None,
                column: None,
            })),
            "sandbox: scheme-boundary stitch failed at ({col}, {row})"
        );
    }
    for (col, row) in [(6, 2), (8, 3)] {
        assert_eq!(
            resolve_pane_link(&vt_scheme, col, row),
            Some(ResolvedLink::Web("https://example.org/docs/guide".into())),
            "https: scheme-boundary stitch failed at ({col}, {row})"
        );
    }
}
