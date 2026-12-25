//! The window is made for these tests, but never shown.

use super::*;
use windows::core::{Interface, VARIANT};
use windows::Win32::System::LibraryLoader::FindResourceW;
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::Controls::EM_GETFIRSTVISIBLELINE;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_RETURN, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    GetNextDlgTabItem, PeekMessageW, DLGC_WANTALLKEYS, DLGC_WANTTAB, GWL_STYLE, OBJID_CLIENT,
    PM_REMOVE, SB_PAGEDOWN, WM_KEYDOWN, WM_QUIT, WM_VSCROLL, WS_VSCROLL,
};

/// None of the folders and files in it exist, so that nothing could happen by accident.
fn install_task() -> Task {
    let cfg = InstallConfig {
        install_dir: PathBuf::from(r"Z:\does not exist\LumaClip"),
        create_desktop_shortcut: true,
        create_start_menu_shortcuts: false,
        autostart_app: false,
        launch_app: true,
        portable_test: true,
    };
    Task::Install { cfg, is_update: true, bytes: 300 << 20 }
}

fn uninstall_task() -> Task {
    Task::Uninstall { dir: PathBuf::from(r"Z:\does not exist") }
}

fn hidden_window(task: Task) -> Box<Window> {
    let no_setup = PathBuf::from(r"Z:\does not exist\LumaClipSetup.exe");
    Window::create(task, no_setup, UserFolders::default()).unwrap()
}

/// Something is in the way of the work, and the window asks.
fn ask(window: &Window, what: Busy) {
    window.enter(Phase::Working);
    lock(&window.shared).in_the_way = Some(what);
    window.on_progress();
}

/// What Windows tells a screen reader about a control: its name and the text in it.
fn read_out(control: HWND) -> (String, String) {
    let mut found = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(control, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut found).unwrap();
        let control = IAccessible::from_raw(found);
        let name = control.get_accName(&VARIANT::from(0)).unwrap_or_default();
        let text = control.get_accValue(&VARIANT::from(0)).unwrap_or_default();
        (name.to_string(), text.to_string().replace("\r\n", "\n"))
    }
}

/// Presses a key the way the message loop hands it on. True if the window was closed by it.
fn press(window: &Window, key: VIRTUAL_KEY) -> bool {
    let msg = MSG {
        hwnd: window.hwnd,
        message: WM_KEYDOWN,
        wParam: WPARAM(key.0 as usize),
        ..Default::default()
    };
    let mut next = MSG::default();
    let mut quit = false;
    unsafe {
        assert!(IsDialogMessageW(window.hwnd, &msg).as_bool(), "the key was not handled");
        // Windows only says that it is over once nothing else is waiting.
        while PeekMessageW(&mut next, None, 0, 0, PM_REMOVE).as_bool() {
            quit |= next.message == WM_QUIT;
        }
    }
    quit
}

#[test]
fn tab_goes_through_the_window_from_top_to_bottom() {
    let order = |window: &Window| -> Vec<i32> {
        let mut control = HWND::default();
        let mut ids = Vec::new();
        loop {
            control = unsafe { GetNextDlgTabItem(window.hwnd, control, false) }.unwrap();
            let id = unsafe { GetDlgCtrlID(control) };
            if ids.contains(&id) {
                return ids;
            }
            ids.push(id);
        }
    };
    let install = [
        IDC_ABOUT,
        IDC_EDIT_DIR,
        IDC_BTN_BROWSE,
        IDC_CHK_DESKTOP,
        IDC_CHK_STARTMENU,
        IDC_CHK_AUTOSTART,
        IDC_CHK_LAUNCH,
        IDC_BTN_CANCEL,
        IDC_BTN_PRIMARY,
    ];
    let window = hidden_window(install_task());
    // The list starts after the first control when there is none to start from.
    let mut ids = order(&window);
    let first = ids.iter().position(|&id| id == IDC_ABOUT).unwrap();
    ids.rotate_left(first);
    assert_eq!(ids, install);
    assert!(window.is_ticked(IDC_CHK_DESKTOP) && !window.is_ticked(IDC_CHK_STARTMENU));

    let window = hidden_window(uninstall_task());
    let mut ids = order(&window);
    ids.sort();
    assert_eq!(ids, [IDC_BTN_PRIMARY, IDC_BTN_CANCEL, IDC_EDIT_DIR, IDC_ABOUT]);
    ask(&window, Busy::Saving);
    let mut ids = order(&window);
    ids.sort();
    assert_eq!(ids, [IDC_BTN_PRIMARY, IDC_BTN_CANCEL, IDC_STATUS, IDC_ABOUT]);
}

/// What is only painted does not exist for a screen reader, and it reads out by itself what
/// gets the keyboard.
#[test]
fn a_screen_reader_finds_the_version_and_what_becomes_of_the_clips() {
    let window = hidden_window(uninstall_task());
    assert_eq!(read_out(window.hwnd).0, format!("LumaClip {APP_VERSION} Uninstaller"));
    let (name, text) = read_out(window.last_focus.get());
    assert_eq!(name, "What is removed and what stays");
    assert!(text.starts_with("Removes LumaClip, its shortcuts and the replay buffer"), "{text}");
    assert!(text.ends_with("\nYour clips, settings and Library stay on this PC."), "{text}");

    let window = hidden_window(install_task());
    assert_eq!(read_out(window.hwnd).0, format!("LumaClip {APP_VERSION} Setup"));
    let (name, text) = read_out(window.control(IDC_ABOUT));
    assert_eq!(name, "What is installed");
    assert!(text.ends_with("About 300 MB.\nYour clips and settings stay as they are."), "{text}");
    assert_eq!(read_out(window.control(IDC_EDIT_DIR)).0, "Folder");
}

#[test]
fn a_question_gets_the_keyboard_so_that_it_is_read_out() {
    let window = hidden_window(install_task());
    assert_eq!(window.last_focus.get(), window.control(IDC_BTN_PRIMARY));
    for (what, news) in [
        (Busy::Exporting, "LumaClip is still making copies or posting.\n"),
        (Busy::Saving, "LumaClip is still saving.\n"),
    ] {
        ask(&window, what);
        assert_eq!(window.last_focus.get(), window.control(IDC_STATUS));
        let (name, text) = read_out(window.control(IDC_STATUS));
        assert_eq!(name, "Status");
        assert!(text.starts_with(news) && text.len() > news.len(), "{text}");
    }
    // The end of it is news as well.
    lock(&window.shared).result = Some(Ok(vec!["A note.".into()]));
    window.on_done();
    assert_eq!(window.last_focus.get(), window.control(IDC_STATUS));
    assert_eq!(read_out(window.control(IDC_STATUS)).1, "LumaClip is installed.\nA note.");
}

/// A box with several lines wants these keys for itself, and then the keyboard cannot leave it.
#[test]
fn the_texts_leave_tab_enter_and_escape_to_the_window() {
    let window = hidden_window(uninstall_task());
    for id in [IDC_ABOUT, IDC_STATUS] {
        for key in [VK_TAB, VK_RETURN, VK_ESCAPE] {
            let msg = MSG {
                hwnd: window.control(id),
                message: WM_KEYDOWN,
                wParam: WPARAM(key.0 as usize),
                ..Default::default()
            };
            let asked = LPARAM(&msg as *const MSG as isize);
            let wants = unsafe { SendMessageW(msg.hwnd, WM_GETDLGCODE, msg.wParam, asked) };
            assert_eq!(wants.0 as u32 & (DLGC_WANTTAB | DLGC_WANTALLKEYS), 0, "{key:?} in {id}");
        }
    }
}

#[test]
fn a_text_is_seen_whole_or_can_be_scrolled() {
    let Task::Install { cfg, bytes, .. } = install_task() else { unreachable!() };
    let first_time = Task::Install { cfg, is_update: false, bytes };
    for task in [install_task(), first_time, uninstall_task()] {
        let window = hidden_window(task);
        assert!(window.fits(window.control(IDC_ABOUT)));

        let status = window.control(IDC_STATUS);
        let has_bar = || unsafe { GetWindowLongPtrW(status, GWL_STYLE) } as u32 & WS_VSCROLL.0 != 0;
        for what in [Busy::Exporting, Busy::Saving] {
            ask(&window, what);
            assert!(window.fits(status) && !has_bar());
        }
        window.say(&"A folder with a recording that is not saved.\n".repeat(12));
        assert!(!window.fits(status) && has_bar());
        unsafe {
            SendMessageW(status, WM_VSCROLL, WPARAM(SB_PAGEDOWN.0 as usize), LPARAM(0));
            assert!(SendMessageW(status, EM_GETFIRSTVISIBLELINE, WPARAM(0), LPARAM(0)).0 > 0);
        }
        window.say("Done.");
        assert!(window.fits(status) && !has_bar());
    }
}

#[test]
fn enter_and_escape_do_what_the_buttons_say() {
    let window = hidden_window(install_task());
    assert!(press(&window, VK_ESCAPE), "Esc closes the window while nothing goes on");

    window.enter(Phase::Working);
    assert!(!press(&window, VK_ESCAPE) && !press(&window, VK_RETURN));
    assert!(lock(&window.shared).answer.is_none());

    // LumaClip is exporting. Only the button itself stops that.
    for key in [VK_ESCAPE, VK_RETURN] {
        window.enter(Phase::InTheWay(Busy::Exporting));
        assert!(!press(&window, key));
        let answer = lock(&window.shared).answer.take();
        assert_eq!(answer, Some((Busy::Exporting, Answer::Cancel)));
        assert_eq!(window.phase.get(), Phase::Working);
    }
    window.enter(Phase::InTheWay(Busy::Exporting));
    window.primary_pressed();
    assert_eq!(lock(&window.shared).answer.take(), Some((Busy::Exporting, Answer::StopIt)));

    window.enter(Phase::Done);
    assert!(press(&window, VK_ESCAPE));
    assert!(press(&window, VK_RETURN));
}

#[test]
fn enter_presses_the_button_that_has_the_keyboard() {
    let question = Phase::InTheWay(Busy::Saving);
    for phase in [Phase::Ready, question] {
        for button in [IDC_BTN_CANCEL, IDC_BTN_BROWSE, IDC_BTN_PRIMARY] {
            assert_eq!(button_for_enter(button, phase), button);
        }
    }
    for elsewhere in [0, IDC_EDIT_DIR, IDC_CHK_LAUNCH, IDC_ABOUT, IDC_STATUS] {
        assert_eq!(button_for_enter(elsewhere, Phase::Ready), IDC_BTN_PRIMARY);
        assert_eq!(button_for_enter(elsewhere, question), IDC_BTN_CANCEL);
    }
}

#[test]
fn where_something_could_be_lost_enter_means_the_harmless_button() {
    for what in [Busy::Exporting, Busy::Saving] {
        let phase = Phase::InTheWay(what);
        assert_eq!(phase.first_button(), IDC_BTN_CANCEL);
        assert_eq!(phase.buttons("Install").1, ("Cancel", true));
    }
    assert_eq!(Phase::Ready.first_button(), IDC_BTN_PRIMARY);
    assert_eq!(Phase::Ready.buttons("Update"), (("Update", true), ("Cancel", true)));
    assert_eq!(Phase::Working.buttons("Update"), (("Update", false), ("Cancel", false)));
    assert_eq!(Phase::Done.buttons("Update").0, ("Finish", true));
}

#[test]
fn an_answer_counts_only_for_the_question_it_was_given_to() {
    let mut front = WindowFront { hwnd: 0, shared: Arc::default() };
    let second = Duration::from_secs(1);
    assert_eq!(front.busy(Busy::Exporting, second), Answer::Wait);
    // The export ends by itself in the moment in which the user says "Stop it now".
    lock(&front.shared).answer = Some((Busy::Exporting, Answer::StopIt));
    front.progress(70, "Closing LumaClip...");
    assert_eq!(front.busy(Busy::Saving, second), Answer::Wait);
    lock(&front.shared).answer = Some((Busy::Exporting, Answer::StopIt));
    assert_eq!(front.busy(Busy::Saving, second), Answer::Wait);
    lock(&front.shared).answer = Some((Busy::Saving, Answer::Cancel));
    assert_eq!(front.busy(Busy::Saving, second), Answer::Cancel);
}

/// Windows ends setup as soon as the window has answered that the user may sign out.
#[test]
fn a_sign_out_waits_for_the_files_and_then_no_swap_begins() {
    let window = hidden_window(install_task());
    let front = || WindowFront { hwnd: 0, shared: window.shared.clone() };
    let mut worker = front();
    worker.swapping(true);
    let swap = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        worker.swapping(false);
    });
    let answered = window.after_swapping();
    assert!(!answered.swapping);

    let mut late = front();
    let late = std::thread::spawn(move || late.swapping(true));
    std::thread::sleep(Duration::from_millis(100));
    assert!(swap.join().is_ok() && !late.is_finished());
    drop(answered);
    late.join().unwrap();
}

/// Windows shows the icon and the details in Explorer. The manifest keeps it from asking for
/// more rights and from blurring the window.
#[test]
fn the_program_has_an_icon_version_details_and_a_manifest() {
    const RT_VERSION: usize = 16;
    const RT_MANIFEST: usize = 24;
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
    for kind in [RT_VERSION, RT_MANIFEST] {
        let found = unsafe { FindResourceW(hinst, PCWSTR(1 as *const u16), PCWSTR(kind as *const u16)) };
        assert!(!found.is_invalid(), "resource {kind}");
    }
    let icon = include_bytes!("../../../../apps/lumaclip-studio/src-tauri/icons/icon.ico");
    let count = u16::from_le_bytes([icon[4], icon[5]]) as usize;
    let widths: Vec<u32> = (0..count)
        .map(|i| match icon[6 + i * 16] {
            0 => 256,
            w => w as u32,
        })
        .collect();
    for wanted in [16, 24, 32, 48, 256] {
        assert!(widths.contains(&wanted), "no {wanted} px picture in icon.ico: {widths:?}");
    }
    for px in [16, 32, 256] {
        let icon = load_icon(hinst, px);
        assert!(!icon.is_invalid(), "the {px} px picture did not load");
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
}

/// VCRUNTIME140.dll is not a part of Windows. Setup would not open on a PC without it.
#[test]
fn setup_needs_no_library_that_windows_does_not_have() {
    let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let library = "vcruntime140.dll".to_uppercase().replace(".DLL", ".dll");
    assert!(!program.windows(library.len()).any(|bytes| bytes == library.as_bytes()));
}
