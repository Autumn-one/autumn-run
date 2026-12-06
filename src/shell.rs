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
        Foundation::{ERROR_CANCELLED, HWND, POINTL, PROPERTYKEY},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
                CoInitializeEx, CoTaskMemFree, CoUninitialize, DVASPECT_CONTENT, FORMATETC,
                IDataObject, IPersistFile, IServiceProvider, STGM_READ,
                StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
                TYMED_HGLOBAL,
            },
            Ole::{
                CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget,
                IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
            Variant::VARIANT,
        },
        UI::Shell::{
            AO_NONE, ApplicationActivationManager, BHID_EnumItems, CSIDL_DESKTOP,
            Common::COMDLG_FILTERSPEC,
            DragFinish, DragQueryFileW, FOLDERID_AppsFolder, FOS_ALLOWMULTISELECT,
            FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS, FOS_PICKFOLDERS,
            FileOpenDialog, HDROP, IApplicationActivationManager, IEnumShellItems, IFileOpenDialog,
            IFolderView, IPersistFolder2, IShellBrowser, IShellDispatch2, IShellFolderViewDual,
            IShellItem, IShellItem2, IShellItemArray, IShellLinkW, IShellWindows, KF_FLAG_DEFAULT,
            PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
            SHCreateItemFromIDList, SHCreateShellItemArrayFromDataObject, SHGetKnownFolderItem,
            SID_STopLevelBrowser, SIGDN, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
            SIGDN_PARENTRELATIVEPARSING, SVGIO_BACKGROUND, SVGIO_SELECTION, SWC_DESKTOP,
            SWFO_NEEDDISPATCH, ShellLink, ShellWindows,
        },
    },
    core::{BSTR, GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, Result, implement, w},
};
use windows_sys::Win32::{
    Graphics::Gdi::*,
    UI::{
        Shell::{SHFILEINFOW, SHGFI_ICON, SHGetFileInfoW},
        WindowsAndMessaging::{
            DI_NORMAL, DestroyIcon, DrawIconEx, GA_ROOT, GetAncestor, HICON, IsWindowVisible,
        },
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

#[derive(Clone, Copy)]
pub enum Picker {
    Programs,
    Executable,
    File,
    Folder,
}

pub fn choose_files(owner: isize, picker: Picker) -> Result<Vec<PathBuf>> {
    tracing::debug!("opening file chooser");
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(w!("选择要添加到秋启的项目"))?;
        dialog.SetOkButtonLabel(w!("选择"))?;
        let flags = FOS_FORCEFILESYSTEM | FOS_NODEREFERENCELINKS;
        match picker {
            Picker::Programs => {
                dialog.SetOptions(flags | FOS_FILEMUSTEXIST | FOS_ALLOWMULTISELECT)?;
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                    pszName: w!("程序和快捷方式"),
                    pszSpec: w!("*.exe;*.lnk;*.url;*.bat;*.cmd;*.com;*.msc;*.appref-ms"),
                }])?;
            }
            Picker::Executable => {
                dialog.SetOptions(flags | FOS_FILEMUSTEXIST)?;
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                    pszName: w!("可执行文件"),
                    pszSpec: w!("*.exe"),
                }])?;
            }
            Picker::File => dialog.SetOptions(flags | FOS_FILEMUSTEXIST)?,
            Picker::Folder => dialog.SetOptions(flags | FOS_PICKFOLDERS)?,
        }
        if let Err(error) = dialog.Show(Some(HWND(owner as _))) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(Vec::new());
            }
            return Err(error);
        }
        let files = dialog.GetResults()?;
        let mut paths = Vec::new();
        for index in 0..files.GetCount()? {
            paths.push(PathBuf::from(item_name(
                &files.GetItemAt(index)?,
                SIGDN_FILESYSPATH,
            )?));
        }
        tracing::debug!(files = paths.len(), "file chooser returned selected files");
        Ok(paths)
    }
}

const APP_ID_KEY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

pub struct InstalledApp {
    pub name: String,
    pub id: String,
}

pub fn installed_apps() -> Result<Vec<InstalledApp>> {
    let mut apps = Vec::new();
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut slot = [None];
            items.Next(&mut slot, None)?;
            let Some(item) = slot[0].take() else { break };
            let id = item
                .cast::<IShellItem2>()
                .and_then(|item| item.GetString(&APP_ID_KEY).map(take_string))
                .or_else(|_| item_name(&item, SIGDN_PARENTRELATIVEPARSING))
                .map(|id| id.to_string_lossy().into_owned());
            if let (Ok(id), Ok(name)) = (id, item_name(&item, SIGDN_NORMALDISPLAY))
                && !id.is_empty()
                && !id.contains(['\\', '/'])
            {
                apps.push(InstalledApp {
                    name: name.to_string_lossy().into_owned(),
                    id,
                });
            }
        }
    }
    apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.id.to_ascii_lowercase()));
    apps.dedup_by(|a, b| a.id.eq_ignore_ascii_case(&b.id));
    Ok(apps)
}

fn take_string(text: PWSTR) -> OsString {
    if text.is_null() {
        return OsString::new();
    }
    unsafe {
        let value = OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        value
    }
}

fn item_name(item: &IShellItem, kind: SIGDN) -> Result<OsString> {
    unsafe { item.GetDisplayName(kind).map(take_string) }
}

pub fn window_app_id(window: isize) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(HWND(window as _)).ok()?;
        let mut value = store.GetValue(&APP_ID_KEY).ok()?;
        let text = PropVariantToStringAlloc(&value).ok().map(take_string);
        let _ = PropVariantClear(&mut value);
        text.map(|text| text.to_string_lossy().into_owned())
            .filter(|text| !text.is_empty())
    }
}

pub fn launch_app(
    owner: windows_sys::Win32::Foundation::HWND,
    id: &str,
    arguments: &str,
    elevated: bool,
) -> anyhow::Result<()> {
    tracing::debug!(app_id = id, "launching an installed app by app ID");
    let target = format!("shell:AppsFolder\\{id}");
    if elevated {
        // Some packaged desktop apps exit immediately if activated at administrator integrity.
        match open_app_from_explorer(&target, arguments) {
            Ok(()) => return Ok(()),
            Err(error) => tracing::debug!(%error, "could not launch the app through Explorer"),
        }
    }
    let id_wide = desktop::wide(id.as_ref());
    let arguments_wide = desktop::wide(arguments.as_ref());
    let activated = unsafe {
        CoCreateInstance::<_, IApplicationActivationManager>(
            &ApplicationActivationManager,
            None,
            CLSCTX_LOCAL_SERVER,
        )
        .and_then(|manager| {
            let _ = windows::Win32::System::Com::CoAllowSetForegroundWindow(&manager, None);
            manager.ActivateApplication(
                PCWSTR(id_wide.as_ptr()),
                PCWSTR(arguments_wide.as_ptr()),
                AO_NONE,
            )
        })
    };
    if activated.is_ok() {
        return Ok(());
    }
    desktop::shell_open(owner, target.as_ref(), arguments, None, false)
}

fn open_app_from_explorer(target: &str, arguments: &str) -> Result<()> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let desktop = windows.FindWindowSW(
            &VARIANT::from(CSIDL_DESKTOP as i32),
            &VARIANT::default(),
            SWC_DESKTOP,
            &mut 0,
            SWFO_NEEDDISPATCH,
        )?;
        let browser: IShellBrowser = desktop
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let view = browser.QueryActiveShellView()?;
        let folder: IShellFolderViewDual = view.GetItemObject(SVGIO_BACKGROUND)?;
        let explorer = folder.Application()?.cast::<IShellDispatch2>()?;
        explorer.ShellExecute(
            &BSTR::from(target),
            &VARIANT::from(BSTR::from(arguments)),
            &VARIANT::default(),
            &VARIANT::from(BSTR::from("open")),
            &VARIANT::from(1),
        )
    }
}

pub fn explorer_selection(
    hwnd: windows_sys::Win32::Foundation::HWND,
) -> anyhow::Result<Vec<PathBuf>> {
    let view = explorer_view(hwnd)?;
    let paths = unsafe {
        let data: IDataObject = view.GetItemObject(SVGIO_SELECTION)?;
        let selection: IShellItemArray = SHCreateShellItemArrayFromDataObject(&data)?;
        (0..selection.GetCount()?)
            .filter_map(|index| {
                item_name(&selection.GetItemAt(index).ok()?, SIGDN_FILESYSPATH)
                    .ok()
                    .map(PathBuf::from)
            })
            .collect()
    };
    Ok(paths)
}

pub fn explorer_folder(hwnd: windows_sys::Win32::Foundation::HWND) -> anyhow::Result<PathBuf> {
    let view = explorer_view(hwnd)?.cast::<IFolderView>()?;
    unsafe {
        let folder: IPersistFolder2 = view.GetFolder()?;
        let pidl = folder.GetCurFolder()?;
        let item = SHCreateItemFromIDList::<IShellItem>(pidl);
        CoTaskMemFree(Some(pidl.cast()));
        Ok(PathBuf::from(item_name(&item?, SIGDN_FILESYSPATH)?))
    }
}

fn explorer_view(
    hwnd: windows_sys::Win32::Foundation::HWND,
) -> anyhow::Result<windows::Win32::UI::Shell::IShellView> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        for index in 0..windows.Count()? {
            let Ok(browser) = windows
                .Item(&VARIANT::from(index))
                .and_then(|window| window.cast::<IServiceProvider>())
                .and_then(|service| service.QueryService::<IShellBrowser>(&SID_STopLevelBrowser))
            else {
                continue;
            };
            if let Ok(window) = browser.GetWindow()
                && (window.0 == hwnd || GetAncestor(window.0, GA_ROOT) == hwnd)
                && let Ok(view) = browser.QueryActiveShellView()
                && view
                    .GetWindow()
                    .is_ok_and(|window| IsWindowVisible(window.0) != 0)
            {
                return Ok(view);
            }
        }
    }
    anyhow::bail!("请先在资源管理器中选择文件或文件夹");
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
