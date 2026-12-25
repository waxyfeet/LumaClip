//! Dragging clips out of the window into another program, as files.

use crate::*;
use lumaclip_daemon::recycle::for_the_shell;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    OleInitialize, OleUninitialize, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetCursorPos, GetWindowThreadProcessId, KillTimer, SetTimer, WindowFromPoint, GA_ROOT,
};

type Answer = tokio::sync::oneshot::Sender<Result<bool, String>>;

thread_local! {
    /// For the main thread: the drag that begins next, and who waits for the answer.
    static NEXT: RefCell<Option<(Vec<PathBuf>, Answer)>> = const { RefCell::new(None) };
    static UNDER_WAY: Cell<bool> = const { Cell::new(false) };
}

/// Drags `files` until the mouse button is let go or Esc is pressed, and says whether
/// another program took them.
///
/// This happens on the main thread, which has the window that the button went down in.
/// Windows runs a message loop of its own meanwhile, so the window stays alive.
pub(crate) async fn drag(app: &AppHandle, files: Vec<PathBuf>) -> Result<bool, String> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        NEXT.set(Some((files, answer)));
        // Not in here: as long as this closure runs, Tauri keeps everything else waiting
        // that the program wants from this thread. A timer is called by the message loop.
        if unsafe { SetTimer(None, 0, 0, Some(begin)) } == 0 {
            NEXT.take();
        }
    })
    .map_err(|e| e.to_string())?;
    answered.await.unwrap_or_else(|_| Err("Windows could not start dragging.".into()))
}

unsafe extern "system" fn begin(_: HWND, _: u32, timer: usize, _: u32) {
    let _ = KillTimer(None, timer);
    let Some((files, answer)) = NEXT.take() else {
        return;
    };
    let mut taken = Ok(false);
    if !UNDER_WAY.replace(true) {
        tracing::info!("Dragging {} file(s) out of the window", files.len());
        taken = drag_files(&files).map_err(|e| format!("Windows could not start dragging ({}).", e.message()));
        tracing::info!("The drag is over, taken by another program: {taken:?}");
        UNDER_WAY.set(false);
    }
    let _ = answer.send(taken);
}

fn drag_files(files: &[PathBuf]) -> windows::core::Result<bool> {
    let _ole = Ole::start()?;
    let data = data_object(files)?;
    // Let go by now: Windows would drop the files where the pointer happens to be.
    if !is_button_down() {
        return Ok(false);
    }
    // Never "move": the clip has to stay where it is. Without a window of ours Windows
    // draws the picture that Explorer would show.
    let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0);
    let done = unsafe { SHDoDragDrop(None, &data, None, allowed)? };
    Ok(done != DROPEFFECT_NONE && !is_pointer_on_own_window())
}

/// The window's own drop target needs OLE too, so Tauri has started it on this thread. It
/// counts how often it was started.
struct Ole;

impl Ole {
    fn start() -> windows::core::Result<Self> {
        unsafe { OleInitialize(None)? };
        Ok(Self)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

/// The shell's name for a file.
struct ItemId(*mut ITEMIDLIST);

impl Drop for ItemId {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

/// What Explorer would hand over for these files. They may be in different folders.
fn data_object(files: &[PathBuf]) -> windows::core::Result<IDataObject> {
    let mut items = Vec::with_capacity(files.len());
    for file in files {
        let mut item = std::ptr::null_mut();
        let file = for_the_shell(file);
        unsafe { SHParseDisplayName(PCWSTR(file.as_ptr()), None, &mut item, 0, None)? };
        items.push(ItemId(item));
    }
    let ids: Vec<*const ITEMIDLIST> = items.iter().map(|item| item.0.cast_const()).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&ids)?.BindToHandler(None, &BHID_DataObject) }
}

/// Either button: on a mouse for the left hand they are swapped, and this asks the mouse.
fn is_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON].iter().any(|key| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
}

/// The window takes dropped files as well, and nothing comes of it.
fn is_pointer_on_own_window() -> bool {
    let mut at = POINT::default();
    let mut process = 0;
    unsafe {
        if GetCursorPos(&mut at).is_ok() {
            // The page belongs to a process of the browser. The window around it is ours.
            GetWindowThreadProcessId(GetAncestor(WindowFromPoint(at), GA_ROOT), Some(&mut process));
        }
    }
    process == std::process::id()
}

/// These stop short of a drag: that would take over the mouse of whoever sits here.
#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::{SHCreateShellItemArrayFromDataObject, IShellItemArray, SIGDN_FILESYSPATH};

    fn files_in(data: &IDataObject) -> Vec<PathBuf> {
        unsafe {
            let items: IShellItemArray = SHCreateShellItemArrayFromDataObject(data).unwrap();
            (0..items.GetCount().unwrap())
                .map(|n| {
                    let name = items.GetItemAt(n).unwrap().GetDisplayName(SIGDN_FILESYSPATH).unwrap();
                    let path = PathBuf::from(name.to_string().unwrap());
                    windows::Win32::System::Com::CoTaskMemFree(Some(name.0.cast()));
                    path
                })
                .collect()
        }
    }

    #[test]
    fn other_programs_get_the_files_themselves() {
        let _ole = Ole::start().unwrap();
        // The shell tells the long name of a folder. The one for temporary files is often
        // known by its short one.
        let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let temp = PathBuf::from(temp.to_string_lossy().trim_start_matches(r"\\?\"));
        let dir = temp.join(format!("lumaclip_drag_{}", Uuid::new_v4()));
        let files: Vec<PathBuf> = ["Clips/Größe & 100%.mp4", "Clips/ドラゴン.mp4", "Older clips/one.mp4"]
            .iter()
            .map(|name| dir.join(name.replace('/', "\\")))
            .collect();
        for file in &files {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "video").unwrap();
        }
        // From a clips folder that somebody wrote with these slashes.
        let written = PathBuf::from(files[0].to_string_lossy().replace('\\', "/"));
        assert_eq!(files_in(&data_object(&[written]).unwrap()), files[..1]);
        for chosen in [&files[..1], &files[..2], &files[..]] {
            let data = data_object(chosen).unwrap();
            assert_eq!(files_in(&data), chosen);
            // The form that every program understands.
            let as_files = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            assert!(unsafe { data.QueryGetData(&as_files) }.is_ok());
        }
        // A file that went away in the meantime is an error and not a drag of the others.
        std::fs::remove_file(&files[1]).unwrap();
        assert!(data_object(&files).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
