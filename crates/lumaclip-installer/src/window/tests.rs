//! The window is made for these tests, but never shown.

use super::*;
use windows::Win32::System::LibraryLoader::FindResourceW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetNextDlgTabItem, PeekMessageW, PM_REMOVE, WM_KEYDOWN, WM_QUIT,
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

fn hidden_window(task: Task) -> Box<Window> {
    let no_setup = PathBuf::from(r"Z:\does not exist\LumaClipSetup.exe");
    Window::create(task, no_setup, UserFolders::default()).unwrap()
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
    let first = ids.iter().position(|&id| id == IDC_EDIT_DIR).unwrap();
    ids.rotate_left(first);
    assert_eq!(ids, install);
    assert!(window.is_ticked(IDC_CHK_DESKTOP) && !window.is_ticked(IDC_CHK_STARTMENU));

    let window = hidden_window(Task::Uninstall { dir: PathBuf::from(r"Z:\does not exist") });
    let mut ids = order(&window);
    ids.sort();
    assert_eq!(ids, [IDC_BTN_PRIMARY, IDC_BTN_CANCEL, IDC_EDIT_DIR]);
}

#[test]
fn enter_and_escape_do_what_the_buttons_say() {
    let window = hidden_window(install_task());
    assert!(press(&window, VK_ESCAPE), "Esc closes the window while nothing goes on");

    window.enter(Phase::Working);
    assert!(!press(&window, VK_ESCAPE) && !press(&window, VK_RETURN));
    assert!(lock(&window.shared).answer.is_none());

    // LumaClip is exporting: Esc calls it off, Enter without a chosen button stops the export.
    for (key, answer) in [(VK_ESCAPE, Answer::Cancel), (VK_RETURN, Answer::StopIt)] {
        window.enter(Phase::InTheWay(Busy::Exporting));
        assert!(!press(&window, key));
        assert_eq!(lock(&window.shared).answer.take(), Some((Busy::Exporting, answer)));
        assert_eq!(window.phase.get(), Phase::Working);
    }

    window.enter(Phase::Done);
    assert!(press(&window, VK_ESCAPE));
    assert!(press(&window, VK_RETURN));
}

#[test]
fn enter_presses_the_button_that_has_the_keyboard() {
    assert_eq!(button_for_enter(IDC_BTN_CANCEL), IDC_BTN_CANCEL);
    assert_eq!(button_for_enter(IDC_BTN_BROWSE), IDC_BTN_BROWSE);
    for elsewhere in [0, IDC_EDIT_DIR, IDC_CHK_LAUNCH, IDC_BTN_PRIMARY] {
        assert_eq!(button_for_enter(elsewhere), IDC_BTN_PRIMARY);
    }
}

#[test]
fn where_something_could_be_lost_the_keyboard_is_on_the_harmless_button() {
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
