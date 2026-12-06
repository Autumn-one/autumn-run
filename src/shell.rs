use std::{
    cell::Cell,
    ffi::OsString,
    mem::size_of,
    num::NonZeroU16,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    slice,
    sync::Arc,
};

use flume::Sender;
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND, POINTL},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, DVASPECT_CONTENT, FORMATETC, IDataObject,
                IPersistFile, STGM_READ, TYMED_HGLOBAL,
            },
            Ole::{
                CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget,
                IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
        },
        UI::Shell::{
            Common::COMDLG_FILTERSPEC, DragFinish, DragQueryFileW, FOS_ALLOWMULTISELECT,
            FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS, FileOpenDialog, HDROP,
            IFileOpenDialog, IShellLinkW, SIGDN_FILESYSPATH, ShellLink,
        },
    },
    core::{HRESULT, Interface, PCWSTR, Ref, Result, implement, w},
};
use windows_sys::Win32::{
    Graphics::Gdi::*,
    UI::{
        Shell::{SHFILEINFOW, SHGFI_ICON, SHGetFileInfoW},
        WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON},
    },
};

use crate::{
    desktop::{self, Event},
    store,
};

pub fn executable_target(path: &Path) -> Option<PathBuf> {
    match store::extension(path).as_str() {
        "EXE" | "COM" => Some(path.to_owned()),
        "LNK" => {
            let target = shortcut_target(path)
                .inspect_err(|error| {
                    tracing::debug!(%error, "could not resolve shortcut target");
                })
                .ok()?;
            matches!(store::extension(&target).as_str(), "EXE" | "COM").then_some(target)
        }
        _ => None,
    }
}

fn shortcut_target(path: &Path) -> Result<PathBuf> {
    let file = desktop::wide(path.as_os_str());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?
            .Load(PCWSTR(file.as_ptr()), STGM_READ)?;
        let mut target = vec![0; 32_768];
        link.GetPath(&mut target, null_mut(), 0)?;
        let length = target
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(target.len());
        Ok(PathBuf::from(OsString::from_wide(&target[..length])))
    }
}

pub fn choose_files(owner: isize) -> Result<Vec<PathBuf>> {
    tracing::debug!("opening file chooser");
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(w!("添加到秋启"))?;
        dialog.SetOkButtonLabel(w!("添加"))?;
        dialog.SetOptions(
            FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_ALLOWMULTISELECT | FOS_NODEREFERENCELINKS,
        )?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("程序和快捷方式"),
            pszSpec: w!("*.exe;*.lnk;*.url;*.bat;*.cmd;*.com;*.msc;*.appref-ms"),
        }])?;
        if let Err(error) = dialog.Show(Some(HWND(owner as _))) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(Vec::new());
            }
            return Err(error);
        }
        let files = dialog.GetResults()?;
        let mut paths = Vec::new();
        for index in 0..files.GetCount()? {
            let name = files.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            paths.push(PathBuf::from(OsString::from_wide(name.as_wide())));
            CoTaskMemFree(Some(name.0.cast()));
        }
        tracing::debug!(files = paths.len(), "file chooser returned selected files");
        Ok(paths)
    }
}

pub fn install_drop_target(
    hwnd: windows_sys::Win32::Foundation::HWND,
    events: Sender<Event>,
    elevated: bool,
) -> Result<()> {
    let hwnd = HWND(hwnd);
    // GPUI 0.2.2 dereferences the CF_HDROP handle before calling DragQueryFileW.
    unsafe { RevokeDragDrop(hwnd)? };
    if elevated {
        // The elevated window uses WM_DROPFILES for file transfers across integrity levels.
        tracing::debug!(mode = "WM_DROPFILES", "configured file drop handling");
        return Ok(());
    }
    let target: IDropTarget = FileDropTarget {
        events,
        accepts_files: Cell::new(false),
    }
    .into();
    unsafe { RegisterDragDrop(hwnd, &target) }?;
    tracing::debug!(mode = "OLE", "configured file drop handling");
    Ok(())
}

#[implement(IDropTarget)]
struct FileDropTarget {
    events: Sender<Event>,
    accepts_files: Cell<bool>,
}

impl IDropTarget_Impl for FileDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let accepts = unsafe { data.ok()?.QueryGetData(&file_format()).is_ok() };
        self.accepts_files.set(accepts);
        set_drop_effect(effect, accepts);
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        set_drop_effect(effect, self.accepts_files.get());
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.accepts_files.set(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let accepts = self.accepts_files.replace(false);
        if set_drop_effect(effect, accepts) {
            let mut medium =
                unsafe { data.ok()?.GetData(&file_format()) }.inspect_err(|error| {
                    tracing::warn!(%error, "could not read dropped file list from Windows");
                })?;
            let paths = unsafe { read_drop_paths(HDROP(medium.u.hGlobal.0)) };
            unsafe { ReleaseStgMedium(&mut medium) };
            if paths.is_empty() {
                tracing::debug!("OLE drop contained no usable file paths");
                set_drop_effect(effect, false);
            } else {
                tracing::debug!(files = paths.len(), "received OLE file drop");
                if self.events.send(Event::Dropped(paths)).is_err() {
                    tracing::debug!("file drop event receiver has closed");
                }
            }
        }
        Ok(())
    }
}

pub fn receive_drop(drop: windows_sys::Win32::UI::Shell::HDROP) -> Vec<PathBuf> {
    let drop = HDROP(drop);
    unsafe {
        let paths = read_drop_paths(drop);
        DragFinish(drop);
        tracing::debug!(files = paths.len(), "received legacy Windows file drop");
        paths
    }
}

fn file_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn set_drop_effect(effect: *mut DROPEFFECT, accepts: bool) -> bool {
    let Some(effect) = (unsafe { effect.as_mut() }) else {
        return false;
    };
    let copy = accepts && (*effect & DROPEFFECT_COPY) != DROPEFFECT_NONE;
    *effect = if copy {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    };
    copy
}

unsafe fn read_drop_paths(drop: HDROP) -> Vec<PathBuf> {
    if drop.0.is_null() {
        return Vec::new();
    }
    let mut paths = Vec::new();
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    for index in 0..count {
        let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
        let mut units = vec![0; length + 1];
        let written = unsafe { DragQueryFileW(drop, index, Some(&mut units)) } as usize;
        if written > 0 {
            paths.push(PathBuf::from(OsString::from_wide(&units[..written])));
        }
    }
    paths
}

pub struct EntryDetails {
    pub path: PathBuf,
    pub icon: Option<Arc<RenderImage>>,
    pub target: Option<PathBuf>,
}

pub fn load_entry_details(paths: Vec<PathBuf>) -> Vec<EntryDetails> {
    // GPUI uses the Windows thread pool for background work. Its threads use the MTA.
    let apartment = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if apartment.is_err() {
        tracing::warn!(hresult = %format_args!("0x{:08x}", apartment.0 as u32), entries = paths.len(), "COM initialization failed while loading launcher icons and targets");
        return Vec::new();
    }
    let details: Vec<_> = paths
        .into_iter()
        .map(|path| EntryDetails {
            icon: load_icon(&path),
            target: executable_target(&path),
            path,
        })
        .collect();
    unsafe { CoUninitialize() };
    tracing::debug!(
        entries = details.len(),
        icons = details
            .iter()
            .filter(|detail| detail.icon.is_some())
            .count(),
        targets = details
            .iter()
            .filter(|detail| detail.target.is_some())
            .count(),
        "loaded entry details"
    );
    details
}

fn load_icon(path: &Path) -> Option<Arc<RenderImage>> {
    let path = desktop::wide(path.as_os_str());
    let mut info = SHFILEINFOW::default();
    if unsafe {
        SHGetFileInfoW(
            path.as_ptr(),
            0,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON,
        )
    } == 0
        || info.hIcon.is_null()
    {
        return None;
    }
    let black = draw_icon(info.hIcon, 0);
    let white = draw_icon(info.hIcon, 255);
    unsafe { DestroyIcon(info.hIcon) };

    // Drawing over both solid colors recovers alpha for modern icons and legacy mask icons.
    let mut pixels = black?;
    let white = white?;
    for (pixel, white) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(white.as_chunks::<4>().0)
    {
        let alpha = 255 - white[0].saturating_sub(pixel[0]);
        pixel[3] = alpha;
        if let Some(alpha) = NonZeroU16::new(u16::from(alpha)) {
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * 255 + alpha.get() / 2) / alpha).min(255) as u8;
            }
        }
    }
    let image = RgbaImage::from_raw(ICON_SIZE as u32, ICON_SIZE as u32, pixels)?;
    Some(Arc::new(RenderImage::new([Frame::new(image)])))
}

const ICON_SIZE: i32 = 48;

fn draw_icon(icon: HICON, background: u8) -> Option<Vec<u8>> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ICON_SIZE,
            biHeight: -ICON_SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut result = None;
        if !bitmap.is_null() {
            let old = SelectObject(dc, bitmap);
            if !old.is_null() {
                let pixels = slice::from_raw_parts_mut(
                    bits.cast::<u8>(),
                    (ICON_SIZE * ICON_SIZE * 4) as usize,
                );
                pixels.fill(background);
                let drawn = DrawIconEx(
                    dc,
                    0,
                    0,
                    icon,
                    ICON_SIZE,
                    ICON_SIZE,
                    0,
                    null_mut(),
                    DI_NORMAL,
                );
                GdiFlush();
                if drawn != 0 {
                    result = Some(pixels.to_vec());
                }
                SelectObject(dc, old);
            }
            DeleteObject(bitmap);
        }
        DeleteDC(dc);
        result
    }
}
