use super::*;
use crossterm::event::{KeyCode, KeyModifiers, MouseEventKind};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Repos(PathBuf);

impl Repos {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "cnl-pty-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&path).unwrap();
        for repo in ["fixture-one", "fixture-two"] {
            assert!(
                Command::new("git")
                    .args(["init", "-q"])
                    .arg(path.join(repo))
                    .status()
                    .unwrap()
                    .success()
            );
        }
        Self(path)
    }
}

impl Drop for Repos {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn output_contains(session: &Session, wanted: &str) {
    output_matches(session, wanted, |output| output.contains(wanted));
}

fn output_matches(session: &Session, wanted: &str, matches: impl Fn(&str) -> bool) {
    let timeout = Instant::now() + Duration::from_secs(10);
    loop {
        let output = session.output.lock().unwrap().parser.screen().contents();
        if matches(&output) {
            return;
        }
        assert!(Instant::now() < timeout, "missing {wanted:?}: {output:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_until(mut observed: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !observed() {
        assert!(Instant::now() < deadline, "PTY did not update");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn interactive_shells_keep_working_directories_and_environment_isolated() {
    let repos = Repos::new();
    let shell = if cfg!(windows) { "cmd" } else { "bash" };
    let first = fs::canonicalize(repos.0.join("fixture-one")).unwrap();
    let second = fs::canonicalize(repos.0.join("fixture-two")).unwrap();
    let mut manager = Manager::default();
    let size = pty_size((100, 28));
    let index = manager
        .attach("org/one", &first, Some(shell), size, false)
        .unwrap();
    let session = &manager.entries[index];
    let cwd = if cfg!(windows) { "cd\r" } else { "pwd\r" };
    assert!(session.send(cwd.as_bytes().to_vec()));
    output_contains(session, "fixture-one");
    let setup = if cfg!(windows) {
        "set CNL_PTY_ISOLATION=session_a\r"
    } else {
        "export CNL_PTY_ISOLATION=session_a\r"
    };
    assert!(session.send(setup.as_bytes().to_vec()));

    let second_index = manager
        .attach("org/two", &second, Some(shell), size, false)
        .unwrap();
    assert_ne!(index, second_index);
    let session = &manager.entries[second_index];
    assert!(session.send(cwd.as_bytes().to_vec()));
    output_contains(session, "fixture-two");
    let query = if cfg!(windows) {
        "echo RESULT:[%CNL_PTY_ISOLATION%]\r"
    } else {
        "echo RESULT:[$CNL_PTY_ISOLATION]\r"
    };
    let empty = if cfg!(windows) {
        "if not defined CNL_PTY_ISOLATION echo RESULT:em^pty\r"
    } else {
        "if [ -z \"$CNL_PTY_ISOLATION\" ]; then echo RESULT:\"empty\"; fi\r"
    };
    assert!(session.send(empty.as_bytes().to_vec()));
    output_contains(session, "RESULT:empty");

    let restored = manager
        .attach("org/one", &first, Some(shell), size, false)
        .unwrap();
    assert_eq!(restored, index);
    let session = &manager.entries[restored];
    assert!(session.send(query.as_bytes().to_vec()));
    output_contains(session, "RESULT:[session_a]");
}

#[test]
fn bash_pty_completes_a_spaced_filename_with_readline() {
    let shell = if cfg!(windows) { "git-bash" } else { "bash" };
    if native::bash_executable(cfg!(windows)).is_none() {
        return;
    }
    let repos = Repos::new();
    let cwd = fs::canonicalize(repos.0.join("fixture-one")).unwrap();
    fs::write(cwd.join("completion-fixture example.txt"), "cnl").unwrap();
    let session = Session::start("fixture", &cwd, Some(shell), pty_size((140, 24)), false).unwrap();
    assert!(session.send(b"printf 'CNL_HISTORY=<%s>\\n' \"${HISTFILE-unset}\"\r".to_vec()));
    output_contains(&session, "CNL_HISTORY=<unset>");
    // Let printf expand the newline so Bash 3.2 stays at the primary prompt.
    assert!(session.send(b"printf 'CNL_TAB_RESULT=<%s>\\n' completion-fixt".to_vec()));
    assert!(session.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)));
    assert!(session.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    output_contains(&session, "CNL_TAB_RESULT=<completion-fixture example.txt>");
}

#[cfg(windows)]
#[test]
fn powershell_opens_in_the_checkout_with_a_standard_windows_prompt() {
    if Command::new("pwsh.exe")
        .args(["-NoLogo", "-NoProfile", "-Command", "exit 0"])
        .output()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return;
    }

    let repos = Repos::new();
    let checkout = repos.0.join("fixture with spaces");
    fs::create_dir(&checkout).unwrap();
    let cwd = fs::canonicalize(checkout).unwrap();
    let visible = crate::workspace::user_path(&cwd);
    assert_ne!(cwd.to_str().unwrap(), visible);
    let session = Session::start(
        "fixture",
        &cwd,
        Some("powershell"),
        pty_size((240, 24)),
        false,
    )
    .unwrap();

    let prompt = format!("PS {visible}>");
    output_contains(&session, &prompt);
    assert_eq!(session.cwd, cwd);
}

#[test]
fn terminal_shows_back_in_footer_and_omits_scroll_hints() {
    use super::workspace::State;

    let workspace = Workspace {
        root: std::env::temp_dir(),
    };
    let flags = crate::cli::app().get_matches_from(["cnl"]);
    let manager = Manager::default();
    for width in [44, 45, 75, 76, 125] {
        let size = (width, 24);
        let (events, _receiver) = std::sync::mpsc::sync_channel(1);
        let state = State::new(
            size,
            Catalog::new(&workspace, &flags, Some(&[])),
            false,
            events,
        );
        let layout = Layout::new(size, &manager.arrangement);
        let (frame, _) = render::frame(&manager, &layout, &state);
        let toolbar = frame.rows[0].contents();
        let footer = frame.rows.last().unwrap().contents();

        assert!(!toolbar.contains('◫'), "{toolbar:?}");
        assert!(toolbar.contains(" Split "), "{toolbar:?}");
        assert_eq!(toolbar.contains("Actions"), width >= 45);
        assert!(!toolbar.contains("F5"));
        assert!(!toolbar.contains("F10"));
        assert!(footer.contains("F10 Back"));
        assert!(!footer.contains("‹/›"));
        assert!(!footer.contains("Shift+PgUp/PgDn"));
        if width >= 80 {
            assert!(footer.contains("F6/F7"));
        }
    }
}

#[test]
fn terminal_keys_keep_native_interrupts_and_cursor_modes() {
    let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(key_bytes(control_c, false).unwrap(), b"\x03");
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(key_bytes(up, false).unwrap(), b"\x1b[A");
    assert_eq!(key_bytes(up, true).unwrap(), b"\x1bOA");
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(key_bytes(tab, false).unwrap(), b"\t");
    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(key_bytes(back_tab, false).unwrap(), b"\x1b[Z");
    let vietnamese = KeyEvent::new(KeyCode::Char('ộ'), KeyModifiers::NONE);
    assert_eq!(key_bytes(vietnamese, false).unwrap(), "ộ".as_bytes());
}

#[test]
fn parsed_output_keeps_unicode_and_ansi_styles_without_host_escape_codes() {
    let mut output = Output::new(pty_size((24, 8)));
    output.parser.process(b"\x1b]52;c;dGVzdA==\x07");
    output.parser.process("\x1b[1;31mViệt 界\x1b[0m".as_bytes());
    let line = terminal_line(output.parser.screen(), 0, 24, |_| None);
    assert_eq!(line.contents().trim_end(), "Việt 界");
    assert!(!line.contents().contains('\x1b'));
    assert!(matches!(
        line.segments().next(),
        Some((Tone::Pty { .. }, "Việt 界"))
    ));
}

#[test]
fn terminal_replies_are_routed_to_the_child() {
    let mut output = Output::new(pty_size((80, 25)));
    assert_eq!(
        output.process(b"\x1b[4;8H\x1b[6n"),
        vec![b"\x1b[4;8R".to_vec()]
    );
    assert!(output.process(b"\x1b]52;c;dGVzdA==\x07").is_empty());
}

#[test]
fn running_shell_observes_resize_and_reports_exit_code() {
    let repos = Repos::new();
    let repo = fs::canonicalize(repos.0.join("fixture-one")).unwrap();
    let shell = if cfg!(windows) { "cmd" } else { "bash" };
    let mut session =
        Session::start("org/one", &repo, Some(shell), pty_size((85, 26)), false).unwrap();
    let ready = "CNL_PTY_READY";
    assert!(session.send(format!("echo {ready}\r").into_bytes()));
    output_matches(&session, ready, |output| {
        output.lines().any(|line| line.trim() == ready)
    });

    let target_size = pty_size((112, 31));
    session.resize(target_size);
    wait_until(|| {
        let output = session.output.lock().unwrap();
        assert!(!output.resize_failed);
        output.parser.screen().size() == dimensions(target_size)
    });
    #[cfg(windows)]
    wait_for_windows_console_size(&session, target_size);
    #[cfg(not(windows))]
    {
        assert!(session.send(b"stty size\r".to_vec()));
        output_matches(&session, "31 112", |output| {
            output.lines().any(|line| line.trim() == "31 112")
        });
    }
    assert!(session.send(b"exit 7\r".to_vec()));
    wait_until(|| {
        let output = session.output.lock().unwrap();
        output
            .exit
            .as_ref()
            .is_some_and(|code| code.as_ref().unwrap().exit_code() == 7)
    });
}

#[cfg(windows)]
fn wait_for_windows_console_size(session: &Session, size: PtySize) {
    let expected = [Some(size.rows), Some(size.cols)];
    let mut actual = [None, None];
    // ConPTY can finish processing a resize after the API call returns.
    // Wait for shell output between probes, and require both dimensions.
    for attempt in 0..3 {
        let start = format!("CNL_MODE_BEGIN_{attempt}");
        let end = format!("CNL_MODE_END_{attempt}");
        let command = format!("echo {start} & mode con & echo {end}\r");
        assert!(session.send(command.into_bytes()));
        output_matches(session, &end, |output| {
            output.lines().any(|line| line.trim() == end)
        });

        let output = session.output.lock().unwrap().parser.screen().contents();
        // MODE reports rows and columns as the first two numeric fields.
        let mut values = output
            .lines()
            .map(str::trim)
            .skip_while(|line| *line != start)
            .skip(1)
            .take_while(|line| *line != end)
            .filter_map(|line| line.split_once(':')?.1.trim().parse::<u16>().ok());
        actual = [values.next(), values.next()];
        if actual == expected {
            return;
        }
    }
    assert_eq!(actual, expected, "CMD console dimensions after resizing");
}

#[test]
fn workspace_reflows_split_and_compact_sidebar_without_changing_focus() {
    use super::layout::{Arrangement, Layout, Sidebar};

    let mut arrangement = Arrangement::default();
    arrangement.activate(1);
    arrangement.split(2);
    assert_eq!(arrangement.active(), Some(2));
    let wide = Layout::new((120, 28), &arrangement);
    let first = wide.panes[0].unwrap();
    let second = wide.panes[1].unwrap();
    let sidebar = wide.sidebar.unwrap();
    assert_eq!(first.body.y, second.body.y);
    assert_eq!(second.body.x, first.body.x + first.body.width + 1);
    assert_eq!(sidebar.x, second.body.x + second.body.width + 1);

    let narrow = Layout::new((60, 28), &arrangement);
    assert!(narrow.sidebar.is_none());
    assert_eq!(narrow.panes[0].unwrap().body.width, 60);
    assert!(narrow.panes[0].unwrap().body.y < narrow.panes[1].unwrap().body.y);

    let tiny = Layout::new((24, 6), &arrangement);
    assert!(tiny.panes[0].is_none());
    assert_eq!(tiny.panes[1].unwrap().id, 2);
    assert_eq!(arrangement.active(), Some(2));

    arrangement.sidebar = Sidebar::Visible;
    arrangement.sidebar_focused = true;
    let picker = Layout::new((24, 8), &arrangement);
    assert_eq!(picker.sidebar.unwrap().width, 24);
    assert!(picker.panes.iter().all(Option::is_none));
}

#[test]
fn moving_session_swaps_visible_panes_without_changing_active_identity() {
    use super::layout::Arrangement;
    let mut arrangement = Arrangement::default();
    arrangement.activate(1);
    arrangement.split(2);
    arrangement.move_pane();
    assert_eq!(arrangement.panes(), [Some(2), Some(1)]);
    assert_eq!(arrangement.active(), Some(2));
    arrangement.activate(3);
    assert_eq!(arrangement.panes(), [Some(3), None]);
    arrangement.close(3, Some(2));
    assert_eq!(arrangement.panes(), [Some(2), Some(1)]);
    assert_eq!(arrangement.active(), Some(2));
}

#[test]
fn divider_drag_cannot_resize_another_terminal_group() {
    use super::workspace::{Catalog, State};
    use crossterm::event::MouseButton;

    let size = (125, 28);
    let workspace = Workspace {
        root: std::env::temp_dir(),
    };
    let flags = crate::cli::app().get_matches_from(["cnl"]);
    let (events, _receiver) = std::sync::mpsc::sync_channel(1);
    let mut state = State::new(
        size,
        Catalog::new(&workspace, &flags, Some(&[])),
        false,
        events,
    );
    let mut manager = Manager::default();
    manager.arrangement.activate(1);
    manager.arrangement.split(2);
    manager.arrangement.activate(3);
    manager.arrangement.split(4);
    manager.arrangement.activate(1);

    let first = Layout::new(size, &manager.arrangement);
    let (_, hits) = render::frame(&manager, &first, &state);
    let x = first.vertical_divider.unwrap();
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: first.area.y,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!state.mouse(&mut manager, &first, &hits, press));
    manager.arrangement.activate(4);
    let second = Layout::new(size, &manager.arrangement);
    let (_, hits) = render::frame(&manager, &second, &state);
    let ratio = manager.arrangement.split_ratio();
    assert!(!state.mouse(
        &mut manager,
        &second,
        &hits,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: x + 12,
            ..press
        }
    ));
    assert_eq!(manager.arrangement.split_ratio(), ratio);
}

#[test]
fn pane_mouse_coordinates_are_relative_to_its_actual_origin() {
    use crossterm::event::{MouseButton, MouseEvent};

    let mut output = Output::new(pty_size((30, 10)));
    output.parser.process(b"\x1b[?1000h\x1b[?1006h");
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 51,
        row: 7,
        modifiers: KeyModifiers::NONE,
    };
    let screen = output.parser.screen();
    assert_eq!(
        mouse_bytes(mouse, screen, (48, 5)).unwrap(),
        b"\x1b[<0;4;3M"
    );
    assert_eq!(mouse_bytes(mouse, screen, (52, 5)), None);
    assert_eq!(mouse_bytes(mouse, screen, (48, 8)), None);
}

#[cfg(windows)]
#[test]
fn conpty_workspace_operations_preserve_live_panes_and_close_only_owned_shell() {
    use crossterm::event::MouseButton;
    use std::sync::mpsc::{Receiver, sync_channel};
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };

    use super::{
        render,
        workspace::{Catalog, Command as Control, Modal, State, WorkspaceEvent},
    };

    fn finish_job(state: &mut State, manager: &mut Manager, receiver: &Receiver<WorkspaceEvent>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let event = receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("terminal operation finished");
            if let WorkspaceEvent::Job(result) = event {
                assert!(result.is_ok(), "{:#}", result.as_ref().err().unwrap());
                state.complete(manager, result);
                return;
            }
        }
    }

    fn key(state: &mut State, manager: &mut Manager, key: KeyCode) {
        let layout = Layout::new(state.size, &manager.arrangement);
        assert!(!state.key(manager, &layout, KeyEvent::new(key, KeyModifiers::NONE)));
    }

    fn send(state: &mut State, manager: &mut Manager, command: &str) {
        state.paste(
            manager,
            &Layout::new(state.size, &manager.arrangement),
            command.to_owned(),
        );
        assert!(state.notice.is_none(), "{:?}", state.notice);
        key(state, manager, KeyCode::Enter);
    }

    fn witness(session: &Session) -> std::os::windows::io::OwnedHandle {
        use std::os::windows::io::FromRawHandle;
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, session.backend.process_id) };
        assert!(!handle.is_null());
        unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) }
    }

    fn process_state(handle: &std::os::windows::io::OwnedHandle, wait_ms: u32) -> u32 {
        use std::os::windows::io::AsRawHandle;
        unsafe { WaitForSingleObject(handle.as_raw_handle(), wait_ms) }
    }

    let repos = Repos::new();
    let workspace = Workspace {
        root: repos.0.clone(),
    };
    let flags = crate::cli::app().get_matches_from([
        std::ffi::OsStr::new("cnl"),
        std::ffi::OsStr::new("--state-dir"),
        repos.0.join("state").as_os_str(),
    ]);
    let rows: Vec<_> = ["fixture-one", "fixture-two"]
        .into_iter()
        .map(|name| {
            let path = fs::canonicalize(repos.0.join(name)).unwrap();
            Row {
                name: name.into(),
                selector: crate::workspace::user_path(&path).into_owned(),
                path: Some(path),
                shell: Some("cmd".into()),
                ..Row::default()
            }
        })
        .collect();
    let (events, receiver) = sync_channel(128);
    let mut state = State::new(
        (125, 30),
        Catalog::new(&workspace, &flags, Some(&rows)),
        false,
        events,
    );
    let mut manager = Manager::default();

    key(&mut state, &mut manager, KeyCode::F(1));
    finish_job(&mut state, &mut manager, &receiver);
    assert!(matches!(state.modal, Some(Modal::Repositories { .. })));
    key(&mut state, &mut manager, KeyCode::Down);
    key(&mut state, &mut manager, KeyCode::Enter);
    assert!(matches!(state.modal, Some(Modal::Shells { .. })));
    key(&mut state, &mut manager, KeyCode::Enter);
    finish_job(&mut state, &mut manager, &receiver);
    let original = manager.active().unwrap().id;
    let original_process = witness(manager.active().unwrap());
    assert_eq!(
        manager.active().unwrap().cwd,
        *rows[1].path.as_ref().unwrap()
    );
    assert_eq!(manager.active().unwrap().shell, "cmd");
    let cwd = manager.active().unwrap().cwd.clone();
    assert_eq!(
        manager
            .attach(
                "other selector",
                &cwd,
                Some("cmd"),
                pty_size(state.size),
                false
            )
            .unwrap(),
        0,
    );
    send(&mut state, &mut manager, "cd");
    let expected = crate::workspace::user_path(&cwd);
    output_matches(manager.active().unwrap(), &expected, |output| {
        output
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case(&expected))
    });
    send(&mut state, &mut manager, "set CNL_SPLIT_CHECK=original");

    let launch_layout = Layout::new(state.size, &manager.arrangement);
    let launch_sidebar = launch_layout.sidebar.unwrap();
    let (_, launch_hits) = render::frame(&manager, &launch_layout, &state);
    let launch_hover = MouseEvent {
        kind: MouseEventKind::Moved,
        row: launch_sidebar.y + 1,
        column: launch_sidebar.x + 2,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!state.mouse(&mut manager, &launch_layout, &launch_hits, launch_hover));
    let (launch_frame, launch_hits) = render::frame(&manager, &launch_layout, &state);
    let row = launch_frame.rows[usize::from(launch_hover.row)].contents();
    assert!(row.ends_with(" ◫  × "), "{row:?}");
    assert!(!state.mouse(
        &mut manager,
        &launch_layout,
        &launch_hits,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: launch_sidebar.right() - 5,
            ..launch_hover
        }
    ));
    finish_job(&mut state, &mut manager, &receiver);
    let split = manager.active().unwrap().id;
    assert_ne!(split, original);
    let size = (124, 28);
    state.size = size;
    let layout = Layout::new(size, &manager.arrangement);
    manager.resize_visible(&layout);
    let first = layout.pane(original).unwrap();
    let second = layout.pane(split).unwrap();
    assert_ne!(first.body.width, second.body.width);
    for pane in [first, second] {
        let entry = manager.session(pane.id).unwrap();
        wait_until(|| {
            entry.output.lock().unwrap().parser.screen().size() == dimensions(pane.size())
        });
    }
    send(
        &mut state,
        &mut manager,
        "if not defined CNL_SPLIT_CHECK echo SPLIT:em^pty",
    );
    output_contains(manager.session(split).unwrap(), "SPLIT:empty");

    let (frame, hits) = render::frame(&manager, &layout, &state);
    let sidebar = layout.sidebar.unwrap();
    let toolbar = frame.rows[0].contents();
    assert!(toolbar.contains(" Unsplit "), "{toolbar:?}");
    assert!(!toolbar.contains('◫'), "{toolbar:?}");
    let heading = frame.rows[usize::from(sidebar.y)].contents();
    assert!(heading.contains("SESSIONS"));
    assert!(!heading.contains(&rows[1].selector));
    assert_eq!(
        hits.at(sidebar.x, sidebar.y + 1),
        Some(render::Hit::Session(original))
    );
    assert_eq!(
        hits.at(sidebar.x, sidebar.y + 2),
        Some(render::Hit::Session(split))
    );
    // Hit regions can exist even when the sidebar rows are blank.
    for (row_index, connector) in [(sidebar.y + 1, "┌"), (sidebar.y + 2, "└")] {
        let row = frame.rows[usize::from(row_index)].contents();
        assert!(
            row.contains(&format!("{connector} ›_ cmd fixture-two")),
            "sidebar session row is missing: {row:?}"
        );
    }
    let blank_sidebar = " ".repeat(usize::from(sidebar.width));
    for row_index in [sidebar.bottom() - 2, sidebar.bottom() - 1] {
        let row = frame.rows[usize::from(row_index)].contents();
        assert!(
            row.ends_with(&blank_sidebar),
            "unexpected sidebar details: {row:?}"
        );
    }
    assert!(
        frame.rows[usize::from(first.body.y - 1)]
            .contents()
            .contains("fixture-two")
    );

    let hover = MouseEvent {
        kind: MouseEventKind::Moved,
        column: sidebar.x + 3,
        row: sidebar.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!state.mouse(&mut manager, &layout, &hits, hover));
    let (_, hovered_hits) = render::frame(&manager, &layout, &state);
    assert_eq!(
        hovered_hits.at(sidebar.right() - 5, hover.row),
        Some(render::Hit::SessionAction(original, Control::Split))
    );
    assert_eq!(
        hovered_hits.at(sidebar.right() - 2, hover.row),
        Some(render::Hit::SessionAction(original, Control::Close))
    );
    let click = |column| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        ..hover
    };
    assert!(!state.mouse(
        &mut manager,
        &layout,
        &hovered_hits,
        click(sidebar.right() - 5)
    ));
    assert_eq!(manager.arrangement.active(), Some(split));
    assert!(state.busy.is_none());
    assert!(!state.mouse(
        &mut manager,
        &layout,
        &hovered_hits,
        click(sidebar.right() - 2)
    ));
    assert!(matches!(state.modal, Some(Modal::Confirm(id, Control::Close)) if id == original));
    assert_eq!(manager.arrangement.active(), Some(split));
    key(&mut state, &mut manager, KeyCode::Esc);

    let split_process = witness(manager.session(split).unwrap());
    let divider = layout.vertical_divider.unwrap();
    for (kind, column) in [
        (MouseEventKind::Down(MouseButton::Left), divider),
        (MouseEventKind::Drag(MouseButton::Left), divider + 9),
        (MouseEventKind::Up(MouseButton::Left), divider + 9),
    ] {
        assert!(!state.mouse(
            &mut manager,
            &layout,
            &hits,
            MouseEvent {
                kind,
                column,
                row: first.body.y,
                modifiers: KeyModifiers::NONE,
            }
        ));
    }
    let resized = Layout::new(size, &manager.arrangement);
    assert!(resized.pane(original).unwrap().body.width > first.body.width);
    state.size = (60, 14);
    let stacked = Layout::new(state.size, &manager.arrangement);
    let initial_row = stacked.horizontal_divider.unwrap();
    for _ in 0..4 {
        let current = Layout::new(state.size, &manager.arrangement);
        assert!(!state.key(
            &mut manager,
            &current,
            KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT)
        ));
    }
    assert!(
        Layout::new(state.size, &manager.arrangement)
            .horizontal_divider
            .unwrap()
            < initial_row
    );
    state.size = size;
    manager.arrangement.set_split_ratio(60);
    let before_key = manager.arrangement.split_ratio();
    assert!(!state.key(
        &mut manager,
        &resized,
        KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT)
    ));
    let ratio = manager.arrangement.split_ratio();
    assert!(ratio < before_key);
    assert!(!state.key(
        &mut manager,
        &resized,
        KeyEvent::new(
            KeyCode::Char('m'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )
    ));
    assert_eq!(
        Layout::new(size, &manager.arrangement)
            .panes
            .iter()
            .flatten()
            .count(),
        1
    );
    assert!(!state.key(
        &mut manager,
        &resized,
        KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )
    ));
    assert_eq!(manager.arrangement.active(), Some(original));
    assert!(!state.key(
        &mut manager,
        &resized,
        KeyEvent::new(
            KeyCode::Char('m'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )
    ));
    assert_eq!(manager.arrangement.split_ratio(), ratio);
    assert_eq!(process_state(&split_process, 0), WAIT_TIMEOUT);
    assert_eq!(process_state(&original_process, 0), WAIT_TIMEOUT);

    key(&mut state, &mut manager, KeyCode::F(4));
    key(&mut state, &mut manager, KeyCode::Char('/'));
    key(&mut state, &mut manager, KeyCode::Char('z'));
    assert!(state.sidebar_ids(&manager).is_empty());
    let filter_layout = Layout::new(state.size, &manager.arrangement);
    let (filter_frame, _) = render::frame(&manager, &filter_layout, &state);
    let filter_y = filter_layout.sidebar.unwrap().y;
    assert!(
        filter_frame.rows[usize::from(filter_y + 1)]
            .contents()
            .trim_end()
            .ends_with("/ z")
    );
    assert!(
        filter_frame.rows[usize::from(filter_y + 2)]
            .contents()
            .trim_end()
            .ends_with("No matching sessions")
    );
    key(&mut state, &mut manager, KeyCode::Esc);
    assert_eq!(state.sidebar_ids(&manager), [original, split]);
    key(&mut state, &mut manager, KeyCode::Down);
    key(&mut state, &mut manager, KeyCode::Enter);
    assert_eq!(manager.arrangement.active(), Some(split));

    let layout = Layout::new(size, &manager.arrangement);
    manager.resize_visible(&layout);
    let first = layout.pane(original).unwrap();
    let (_, hits) = render::frame(&manager, &layout, &state);

    assert!(!state.mouse(
        &mut manager,
        &layout,
        &hits,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sidebar.x + 2,
            row: sidebar.y + 1,
            modifiers: KeyModifiers::NONE,
        },
    ));
    assert_eq!(manager.active().unwrap().id, original);
    send(&mut state, &mut manager, "echo CHECK:[%CNL_SPLIT_CHECK%]");
    output_contains(manager.session(original).unwrap(), "CHECK:[original]");
    state.command(&mut manager, Control::Find);
    for ch in "CHECK:[original]".chars() {
        key(&mut state, &mut manager, KeyCode::Char(ch));
    }
    assert!(state.find.as_ref().unwrap().hit.is_some());
    {
        let mut output = manager.session(original).unwrap().output.lock().unwrap();
        output.process(b"\x1b[6n");
        assert!(state.find.as_ref().unwrap().visible(&output).is_some());
    }
    let (frame, _) = render::frame(&manager, &layout, &state);
    assert!(frame.rows.iter().any(|line| line.has(Tone::Match)));
    key(&mut state, &mut manager, KeyCode::Esc);
    assert!(state.find.is_none());

    let target = {
        let output = manager.session(original).unwrap().output.lock().unwrap();
        let screen = output.parser.screen();
        (0..screen.size().0.get())
            .find(|&row| screen.contents_between(row, 0, row, 16) == "CHECK:[original]")
            .unwrap()
    };
    for (kind, col) in [
        (MouseEventKind::Down(MouseButton::Left), 0),
        (MouseEventKind::Drag(MouseButton::Left), 15),
        (MouseEventKind::Up(MouseButton::Left), 15),
    ] {
        assert!(!state.mouse(
            &mut manager,
            &layout,
            &hits,
            MouseEvent {
                kind,
                column: first.body.x + col,
                row: first.body.y + target,
                modifiers: KeyModifiers::SHIFT,
            }
        ));
    }
    let mut output = manager.session(original).unwrap().output.lock().unwrap();
    output.process(b"\x1b[6n");
    let marked = state.marked.as_ref().unwrap();
    assert!(marked.has_range);
    assert!(marked.valid(original, &output));
    assert_eq!(
        marked.cells.text(output.parser.screen()),
        "CHECK:[original]"
    );
    drop(output);
    #[derive(Default)]
    struct RecordedClipboard(String);
    impl crate::tui::clipboard::Clipboard for RecordedClipboard {
        fn set_text(
            &mut self,
            text: &str,
        ) -> std::result::Result<(), crate::tui::clipboard::ClipboardError> {
            self.0 = text.to_owned();
            Ok(())
        }
        fn get_text(
            &mut self,
        ) -> std::result::Result<String, crate::tui::clipboard::ClipboardError> {
            Ok(self.0.clone())
        }
    }
    let mut clipboard = RecordedClipboard::default();
    state.copy_selection(&manager, &mut clipboard);
    assert_eq!(clipboard.0, "CHECK:[original]");
    key(&mut state, &mut manager, KeyCode::Esc);

    state.command(&mut manager, Control::MovePane);
    state.command(&mut manager, Control::MoveDown);
    assert_eq!(manager.arrangement.panes(), [Some(split), Some(original)]);
    assert_eq!(
        manager
            .entries
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        [split, original]
    );
    assert_eq!(process_state(&original_process, 0), WAIT_TIMEOUT);

    key(&mut state, &mut manager, KeyCode::F(2));
    send(&mut state, &mut manager, "Kiểm tra 界");
    assert_eq!(manager.active().unwrap().title(), "Kiểm tra 界");
    assert_eq!(manager.active().unwrap().repository, "fixture-two");
    assert_eq!(
        manager.active().unwrap().cwd,
        *rows[1].path.as_ref().unwrap()
    );

    key(&mut state, &mut manager, KeyCode::F(1));
    finish_job(&mut state, &mut manager, &receiver);
    send(&mut state, &mut manager, "fixture-one");
    assert!(matches!(state.modal, Some(Modal::Shells { .. })));
    key(&mut state, &mut manager, KeyCode::Enter);
    finish_job(&mut state, &mut manager, &receiver);

    let standalone = manager.active().unwrap().id;
    let standalone_process = witness(manager.active().unwrap());
    assert_eq!(manager.active().unwrap().repository, "fixture-one");
    let solo = Layout::new(size, &manager.arrangement);
    assert_eq!(solo.panes.iter().flatten().count(), 1);
    assert!(solo.pane(standalone).is_some());
    assert_eq!(process_state(&original_process, 0), WAIT_TIMEOUT);
    assert_eq!(process_state(&split_process, 0), WAIT_TIMEOUT);

    let side = solo.sidebar.unwrap();
    let (solo_frame, solo_hits) = render::frame(&manager, &solo, &state);
    assert!(
        solo_frame.rows[usize::from(side.y + 1)]
            .contents()
            .contains("┌ ›_ cmd fixture-two")
    );
    assert!(
        solo_frame.rows[usize::from(side.y + 2)]
            .contents()
            .contains("└ ›_ cmd Kiểm tra 界")
    );
    assert_eq!(
        solo_hits.at(side.x, side.y + 2),
        Some(render::Hit::Session(original))
    );
    for width in [88, 124, 160] {
        let resized = (width, size.1);
        state.size = resized;
        let layout = Layout::new(resized, &manager.arrangement);
        let sidebar = layout.sidebar.unwrap();
        let y = sidebar.y + 3;
        let (frame, hits) = render::frame(&manager, &layout, &state);
        let row = frame.rows[usize::from(y)].contents();
        let icon_column = |row: &str| {
            row.find("_ ")
                .map(|byte| unicode_width::UnicodeWidthStr::width(&row[..byte]))
        };
        for member_y in [sidebar.y + 1, sidebar.y + 2] {
            assert_eq!(
                icon_column(frame.rows[usize::from(member_y)].contents()),
                icon_column(row),
                "terminal icons must align at window width {width}"
            );
        }
        assert_eq!(icon_column(row), Some(usize::from(sidebar.x + 4)));
        assert!(!state.mouse(
            &mut manager,
            &layout,
            &hits,
            MouseEvent {
                kind: MouseEventKind::Moved,
                column: sidebar.x + 3,
                row: y,
                modifiers: KeyModifiers::NONE,
            }
        ));
        let (frame, hits) = render::frame(&manager, &layout, &state);
        let hovered = frame.rows[usize::from(y)].contents();
        assert_eq!(icon_column(hovered), icon_column(row));
        assert!(hovered.ends_with(" ◫  × "), "{hovered:?}");
        assert_eq!(
            hits.at(sidebar.right() - 5, y),
            Some(render::Hit::SessionAction(standalone, Control::Split))
        );
        assert_eq!(
            hits.at(sidebar.right() - 2, y),
            Some(render::Hit::SessionAction(standalone, Control::Close))
        );
    }
    state.size = size;
    state.sidebar_hover = None;
    let click = |row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: side.x + 2,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!state.mouse(&mut manager, &solo, &solo_hits, click(side.y + 2)));
    assert_eq!(manager.arrangement.active(), Some(original));
    let restored = Layout::new(size, &manager.arrangement);
    assert!(restored.pane(original).is_some() && restored.pane(split).is_some());
    assert!(restored.pane(standalone).is_none());
    send(
        &mut state,
        &mut manager,
        "echo RESTORED:[%CNL_SPLIT_CHECK%]",
    );
    output_contains(manager.session(original).unwrap(), "RESTORED:[original]");

    let (_, restored_hits) = render::frame(&manager, &restored, &state);
    assert_eq!(
        restored_hits.at(side.x, side.y + 3),
        Some(render::Hit::Session(standalone))
    );
    assert!(!state.mouse(&mut manager, &restored, &restored_hits, click(side.y + 3)));
    key(&mut state, &mut manager, KeyCode::F(8));
    assert!(matches!(state.modal, Some(Modal::Confirm(id, Control::Close)) if id == standalone));
    key(&mut state, &mut manager, KeyCode::Enter);
    finish_job(&mut state, &mut manager, &receiver);
    assert_eq!(process_state(&standalone_process, 2000), WAIT_OBJECT_0);
    assert_eq!(manager.arrangement.active(), Some(original));
    let restored = Layout::new(size, &manager.arrangement);
    assert!(restored.pane(original).is_some() && restored.pane(split).is_some());
    assert_eq!(process_state(&split_process, 0), WAIT_TIMEOUT);

    state.command(&mut manager, Control::Duplicate);
    finish_job(&mut state, &mut manager, &receiver);
    let duplicate = manager.active().unwrap().id;
    let duplicate_process = witness(manager.active().unwrap());
    assert_ne!(duplicate, original);
    assert_eq!(
        manager.active().unwrap().cwd,
        *rows[1].path.as_ref().unwrap()
    );
    assert_eq!(manager.active().unwrap().shell, "cmd");
    send(
        &mut state,
        &mut manager,
        "if not defined CNL_SPLIT_CHECK echo DUPE:em^pty",
    );
    output_contains(manager.session(duplicate).unwrap(), "DUPE:empty");

    key(&mut state, &mut manager, KeyCode::F(8));
    assert!(matches!(state.modal, Some(Modal::Confirm(id, Control::Close)) if id == duplicate));
    key(&mut state, &mut manager, KeyCode::Esc);
    assert_eq!(process_state(&duplicate_process, 0), WAIT_TIMEOUT);
    key(&mut state, &mut manager, KeyCode::F(8));
    key(&mut state, &mut manager, KeyCode::Enter);
    finish_job(&mut state, &mut manager, &receiver);
    assert!(manager.session(duplicate).is_none());
    let (remaining, groups) = state.sidebar_rows(&manager);
    assert_eq!(remaining, [split, original]);
    assert_eq!(groups.as_slice(), std::slice::from_ref(&(0..2)));
    assert_eq!(manager.arrangement.active(), Some(original));
    assert_eq!(process_state(&duplicate_process, 2000), WAIT_OBJECT_0);
    assert_eq!(process_state(&original_process, 0), WAIT_TIMEOUT);

    manager.arrangement.activate(original);
    key(&mut state, &mut manager, KeyCode::F(9));
    key(&mut state, &mut manager, KeyCode::Enter);
    finish_job(&mut state, &mut manager, &receiver);
    finish_job(&mut state, &mut manager, &receiver);
    assert_eq!(manager.active().unwrap().id, original);
    assert_eq!(manager.active().unwrap().title(), "Kiểm tra 界");
    assert_eq!(process_state(&original_process, 2000), WAIT_OBJECT_0);
    assert_eq!(process_state(&split_process, 0), WAIT_TIMEOUT);
    assert_eq!(manager.arrangement.panes(), [Some(split), Some(original)]);
    send(
        &mut state,
        &mut manager,
        "if not defined CNL_SPLIT_CHECK echo RST:em^pty",
    );
    output_contains(manager.session(original).unwrap(), "RST:empty");
}
