use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};

use windows::core::w;
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{Dwm::*, Gdi::*},
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        Controls::*,
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{
            GetFocus, IsWindowEnabled, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
            VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

use super::{
    HELP_TEXT, MESSAGE, TAB_FIRST, TABS, control, dialog_rect, send, tab_index, window_text,
};

const HOVER_PROPERTY: *const u16 = w!("AutumnRun.ActionDialog.Hover").as_ptr();
const ICONS: [&str; TABS.len()] = [
    "\u{ECAA}", "\u{E8B7}", "\u{E765}", "\u{E713}", "\u{E737}", "\u{E8C8}",
];

thread_local! {
    static PALETTE: Cell<Option<Palette>> = const { Cell::new(None) };
    static ICON_FONT: RefCell<Option<IconFont>> = const { RefCell::new(None) };
}

const fn rgb(hex: u32) -> COLORREF {
    ((hex & 0xff) << 16) | (hex & 0xff00) | ((hex >> 16) & 0xff)
}

#[derive(Clone, Copy)]
struct Palette {
    paper: COLORREF,
    rail: COLORREF,
    field: COLORREF,
    line: COLORREF,
    outline: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    on_accent: COLORREF,
    strong: COLORREF,
    selection: COLORREF,
    selected_text: COLORREF,
    hover: COLORREF,
    error: COLORREF,
    disabled: COLORREF,
}

impl Palette {
    fn current() -> Self {
        PALETTE.with(|cache| {
            cache.get().unwrap_or_else(|| {
                let palette = Self::from_system();
                cache.set(Some(palette));
                palette
            })
        })
    }

    fn from_system() -> Self {
        if high_contrast() {
            let color = |role| unsafe { GetSysColor(role) };
            return Self {
                paper: color(COLOR_WINDOW),
                rail: color(COLOR_BTNFACE),
                field: color(COLOR_WINDOW),
                line: color(COLOR_WINDOWTEXT),
                outline: color(COLOR_WINDOWTEXT),
                text: color(COLOR_WINDOWTEXT),
                muted: color(COLOR_WINDOWTEXT),
                accent: color(COLOR_HIGHLIGHT),
                on_accent: color(COLOR_HIGHLIGHTTEXT),
                strong: color(COLOR_HIGHLIGHT),
                selection: color(COLOR_HIGHLIGHT),
                selected_text: color(COLOR_HIGHLIGHTTEXT),
                hover: color(COLOR_BTNFACE),
                error: color(COLOR_WINDOWTEXT),
                disabled: color(COLOR_BTNFACE),
            };
        }
        Self {
            paper: rgb(0xFFFDF9),
            rail: rgb(0xF7F1E9),
            field: rgb(0xFFFFFF),
            line: rgb(0xE9DFD3),
            outline: rgb(0xD6C9B9),
            text: rgb(0x322A24),
            muted: rgb(0x736459),
            accent: rgb(0x985223),
            on_accent: rgb(0xFFFFFF),
            strong: rgb(0x7E3E17),
            selection: rgb(0xF3E1D0),
            selected_text: rgb(0x713B1D),
            hover: rgb(0xF8ECE1),
            error: rgb(0xA3322F),
            disabled: rgb(0xF5F0E8),
        }
    }
}

fn high_contrast() -> bool {
    let mut settings = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            settings.cbSize,
            (&mut settings as *mut HIGHCONTRASTW).cast(),
            0,
        ) != 0
            && settings.dwFlags & HCF_HIGHCONTRASTON != 0
    }
}

pub(super) fn init_frame(hwnd: HWND) {
    PALETTE.set(None);
    if high_contrast() {
        return;
    }
    let palette = Palette::current();
    for (attribute, value) in [
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32),
        (DWMWA_CAPTION_COLOR, palette.paper),
        (DWMWA_TEXT_COLOR, palette.text),
        (DWMWA_BORDER_COLOR, palette.outline),
    ] {
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&value as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
    }
}

pub(super) fn paint_chrome(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    rail_width: i16,
    footer_top: i16,
) -> Option<isize> {
    match message {
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            PALETTE.set(None);
            unsafe {
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                );
            }
            None
        }
        WM_ERASEBKGND => {
            let palette = Palette::current();
            let dc = wparam as HDC;
            let mut client = RECT::default();
            unsafe { GetClientRect(hwnd, &mut client) };
            fill(dc, client, palette.paper);
            let margins = dialog_rect(hwnd, (0, 0, rail_width, footer_top));
            if rail_width != 0 {
                fill(dc, margins, palette.rail);
                fill(
                    dc,
                    RECT {
                        left: margins.right - 1,
                        ..margins
                    },
                    palette.line,
                );
            }
            fill(
                dc,
                RECT {
                    top: margins.bottom,
                    ..client
                },
                palette.rail,
            );
            fill(
                dc,
                RECT {
                    top: margins.bottom,
                    bottom: margins.bottom + 1,
                    ..client
                },
                palette.line,
            );
            Some(1)
        }
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX
        | WM_CTLCOLORBTN => {
            let palette = Palette::current();
            let dc = wparam as HDC;
            let child = lparam as HWND;
            let id = unsafe { GetDlgCtrlID(child) };
            let (foreground, background) = match message {
                WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => (palette.text, palette.field),
                WM_CTLCOLORSTATIC if id == MESSAGE => (
                    if rail_width != 0 {
                        palette.error
                    } else {
                        palette.muted
                    },
                    palette.rail,
                ),
                WM_CTLCOLORSTATIC if id == HELP_TEXT => (palette.muted, palette.paper),
                WM_CTLCOLORSTATIC if !child.is_null() && unsafe { IsWindowEnabled(child) } == 0 => {
                    (palette.muted, palette.disabled)
                }
                _ => (palette.text, palette.paper),
            };
            unsafe {
                SetTextColor(dc, foreground);
                SetBkColor(dc, background);
                SetBkMode(dc, TRANSPARENT as i32);
                SetDCBrushColor(dc, background);
                Some(GetStockObject(DC_BRUSH) as isize)
            }
        }
        WM_MEASUREITEM => {
            let item = unsafe { (lparam as *mut MEASUREITEMSTRUCT).as_mut()? };
            let height = match item.CtlType {
                ODT_LISTBOX => 17,
                ODT_COMBOBOX => 15,
                _ => return None,
            };
            item.itemHeight = dialog_rect(hwnd, (0, 0, 0, height)).bottom as u32;
            Some(1)
        }
        _ => None,
    }
}

pub(super) fn setup_button(hwnd: HWND) {
    unsafe { SetWindowSubclass(hwnd, Some(button_proc), 1, 0) };
}

unsafe extern "system" fn button_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass: usize,
    _: usize,
) -> LRESULT {
    let id = unsafe { GetDlgCtrlID(hwnd) };
    match message {
        BM_SETSTYLE
            if matches!(
                wparam as i32 & BS_TYPEMASK,
                BS_DEFPUSHBUTTON | BS_PUSHBUTTON
            ) =>
        {
            unsafe { InvalidateRect(hwnd, null(), 0) };
            return 0;
        }
        WM_GETDLGCODE if tab_index(id).is_some() => {
            return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
                | DLGC_WANTARROWS as isize;
        }
        WM_KEYDOWN if let Some(index) = tab_index(id) => {
            let next = match wparam as u16 {
                VK_UP | VK_LEFT => (index + TABS.len() - 1) % TABS.len(),
                VK_DOWN | VK_RIGHT => (index + 1) % TABS.len(),
                VK_HOME => 0,
                VK_END => TABS.len() - 1,
                _ => index,
            };
            if next != index {
                let parent = unsafe { GetParent(hwnd) };
                let id = TAB_FIRST + next as i32;
                let button = control(parent, id);
                send(parent, WM_COMMAND, id as usize, button as LPARAM);
                unsafe { SetFocus(button) };
                return 0;
            }
        }
        WM_MOUSEMOVE if unsafe { GetPropW(hwnd, HOVER_PROPERTY) }.is_null() => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                if TrackMouseEvent(&mut track) != 0 {
                    SetPropW(hwnd, HOVER_PROPERTY, 1 as _);
                    InvalidateRect(hwnd, null(), 0);
                }
            }
        }
        WM_MOUSELEAVE => unsafe {
            RemovePropW(hwnd, HOVER_PROPERTY);
            InvalidateRect(hwnd, null(), 0);
        },
        WM_NCDESTROY => unsafe {
            RemovePropW(hwnd, HOVER_PROPERTY);
            RemoveWindowSubclass(hwnd, Some(button_proc), subclass);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

pub(super) fn draw_item(lparam: LPARAM, active: Option<usize>) -> isize {
    let Some(item) = (unsafe { (lparam as *const DRAWITEMSTRUCT).as_ref() }) else {
        return 0;
    };
    let palette = Palette::current();
    match item.CtlType {
        ODT_BUTTON => draw_button(item, active, &palette),
        ODT_COMBOBOX | ODT_LISTBOX => draw_option(item, &palette),
        _ => return 0,
    }
    1
}

fn draw_button(item: &DRAWITEMSTRUCT, active: Option<usize>, palette: &Palette) {
    let hwnd = item.hwndItem;
    let dc = item.hDC;
    let rect = item.rcItem;
    let id = item.CtlID as i32;
    let tab = tab_index(id);
    let checked = tab.is_some() && tab == active;
    let footer = matches!(id, IDOK | IDCANCEL);
    let disabled = item.itemState & ODS_DISABLED != 0;
    let pressed = item.itemState & ODS_SELECTED != 0;
    let hovered = !unsafe { GetPropW(hwnd, HOVER_PROPERTY) }.is_null();
    let focused = item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0;
    fill(
        dc,
        rect,
        if tab.is_some() || footer {
            palette.rail
        } else {
            palette.paper
        },
    );
    let (background, mut border, foreground) = if disabled {
        (palette.disabled, palette.line, palette.muted)
    } else if id == IDOK {
        let face = if pressed || hovered {
            palette.strong
        } else {
            palette.accent
        };
        (face, face, palette.on_accent)
    } else if checked {
        (palette.selection, palette.selection, palette.selected_text)
    } else if tab.is_some() {
        let face = if pressed || hovered {
            palette.hover
        } else {
            palette.rail
        };
        (face, face, palette.text)
    } else {
        let face = if pressed || hovered {
            palette.hover
        } else {
            palette.field
        };
        (face, palette.outline, palette.text)
    };
    if focused {
        border = if id == IDOK {
            palette.text
        } else {
            palette.accent
        };
    }
    rounded(dc, rect, background, border, scaled(hwnd, 7));
    if checked {
        let mark = RECT {
            left: rect.left + scaled(hwnd, 2),
            right: rect.left + scaled(hwnd, 4),
            top: rect.top + scaled(hwnd, 7),
            bottom: rect.bottom - scaled(hwnd, 7),
        };
        // Keep the selection mark visible even on a system highlight background.
        rounded(
            dc,
            mark,
            palette.selected_text,
            palette.selected_text,
            scaled(hwnd, 2),
        );
    }
    let mut label = rect;
    let align = if let Some(index) = tab {
        let glyph_rect = RECT {
            left: rect.left + scaled(hwnd, 10),
            right: rect.left + scaled(hwnd, 29),
            ..rect
        };
        draw_icon(
            hwnd,
            dc,
            glyph_rect,
            ICONS[index],
            if checked { foreground } else { palette.muted },
        );
        label.left += scaled(hwnd, 34);
        label.right -= scaled(hwnd, 4);
        DT_LEFT
    } else {
        label.left += scaled(hwnd, 4);
        label.right -= scaled(hwnd, 4);
        DT_CENTER
    };
    draw_text(
        dc,
        label,
        &window_text(hwnd),
        foreground,
        align,
        send(hwnd, WM_GETFONT, 0, 0) as HFONT,
    );
    if focused && id == IDOK {
        let inset = scaled(hwnd, 3);
        let focus = RECT {
            left: rect.left + inset,
            top: rect.top + inset,
            right: rect.right - inset,
            bottom: rect.bottom - inset,
        };
        unsafe { DrawFocusRect(dc, &focus) };
    }
}

fn draw_option(item: &DRAWITEMSTRUCT, palette: &Palette) {
    let dc = item.hDC;
    let hwnd = item.hwndItem;
    let combo = item.CtlType == ODT_COMBOBOX;
    let selected = item.itemState & ODS_SELECTED != 0 && item.itemState & ODS_COMBOBOXEDIT == 0;
    let disabled = item.itemState & ODS_DISABLED != 0;
    let rect = item.rcItem;
    fill(
        dc,
        rect,
        if disabled {
            palette.disabled
        } else {
            palette.field
        },
    );
    if item.itemID == u32::MAX {
        return;
    }
    let mut label = rect;
    label.left += scaled(hwnd, if combo { 7 } else { 12 });
    label.right -= scaled(hwnd, 6);
    if selected {
        let inset = scaled(hwnd, 3);
        let pill = RECT {
            left: rect.left + inset,
            top: rect.top + 1,
            right: rect.right - inset,
            bottom: rect.bottom - 1,
        };
        rounded(
            dc,
            pill,
            palette.selection,
            palette.selection,
            scaled(hwnd, 5),
        );
    }
    let (length, fetch) = if combo {
        (CB_GETLBTEXTLEN, CB_GETLBTEXT)
    } else {
        (LB_GETTEXTLEN, LB_GETTEXT)
    };
    let length = send(hwnd, length, item.itemID as usize, 0);
    if length < 0 {
        return;
    }
    let mut text = vec![0u16; length as usize + 1];
    send(
        hwnd,
        fetch,
        item.itemID as usize,
        text.as_mut_ptr() as LPARAM,
    );
    let label_text = String::from_utf16_lossy(&text[..length as usize]);
    let color = if selected {
        palette.selected_text
    } else if disabled {
        palette.muted
    } else {
        palette.text
    };
    draw_text(
        dc,
        label,
        &label_text,
        color,
        DT_LEFT,
        send(hwnd, WM_GETFONT, 0, 0) as HFONT,
    );
    if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
        unsafe { DrawFocusRect(dc, &rect) };
    }
}

struct IconFont {
    height: i32,
    handle: HFONT,
}

impl Drop for IconFont {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.handle) };
    }
}

fn draw_icon(hwnd: HWND, dc: HDC, rect: RECT, symbol: &str, color: COLORREF) {
    let height = -scaled(hwnd, 17);
    ICON_FONT.with_borrow_mut(|cache| {
        if let Some(font) = cache.as_ref().filter(|font| font.height == height) {
            draw_text(dc, rect, symbol, color, DT_CENTER, font.handle);
            return;
        }
        let font = unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                OUT_DEFAULT_PRECIS.into(),
                CLIP_DEFAULT_PRECIS.into(),
                CLEARTYPE_QUALITY.into(),
                DEFAULT_PITCH.into(),
                w!("Segoe MDL2 Assets").as_ptr(),
            )
        };
        if !font.is_null() {
            draw_text(dc, rect, symbol, color, DT_CENTER, font);
            *cache = Some(IconFont {
                height,
                handle: font,
            });
        }
    });
}

fn draw_text(
    dc: HDC,
    mut rect: RECT,
    text: &str,
    color: COLORREF,
    align: DRAW_TEXT_FORMAT,
    font: HFONT,
) {
    let text = super::desktop::wide(text.as_ref());
    unsafe {
        let old_font = if font.is_null() {
            null_mut()
        } else {
            SelectObject(dc, font)
        };
        let old_mode = SetBkMode(dc, TRANSPARENT as i32);
        let old_color = SetTextColor(dc, color);
        DrawTextW(
            dc,
            text.as_ptr(),
            -1,
            &mut rect,
            align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SetTextColor(dc, old_color);
        SetBkMode(dc, old_mode);
        if !old_font.is_null() {
            SelectObject(dc, old_font);
        }
    }
}

fn rounded(dc: HDC, rect: RECT, background: COLORREF, border: COLORREF, radius: i32) {
    unsafe {
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let pen = SelectObject(dc, GetStockObject(DC_PEN));
        let old_brush_color = SetDCBrushColor(dc, background);
        let old_pen_color = SetDCPenColor(dc, border);
        RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SetDCPenColor(dc, old_pen_color);
        SetDCBrushColor(dc, old_brush_color);
        SelectObject(dc, pen);
        SelectObject(dc, brush);
    }
}

fn fill(dc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    }
}

fn scaled(hwnd: HWND, pixels: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    (pixels * dpi + 48) / 96
}

pub(super) fn field(hwnd: HWND, edit: bool) {
    let left = scaled(hwnd, 8);
    let right = left << 16;
    if edit {
        send(
            hwnd,
            EM_SETMARGINS,
            (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
            (left | right) as LPARAM,
        );
    }
    unsafe {
        let layout = if !edit {
            0
        } else if GetWindowLongPtrW(hwnd, GWL_STYLE) as i32 & ES_MULTILINE != 0 {
            2
        } else {
            1
        };
        SetWindowSubclass(hwnd, Some(field_proc), 1, layout);
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

unsafe extern "system" fn field_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass: usize,
    layout: usize,
) -> LRESULT {
    let single_line = layout == 1;
    if message == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(hwnd, Some(field_proc), subclass) };
    }
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    match message {
        WM_NCCALCSIZE if layout != 0 => {
            // In both forms of WM_NCCALCSIZE, the new client rectangle is first.
            if let Some(rect) = unsafe { (lparam as *mut RECT).as_mut() } {
                let inset = if single_line { scaled(hwnd, 6) } else { 1 };
                let inset = inset.min(((rect.bottom - rect.top - 2) / 2).max(0));
                rect.left += 1;
                rect.right -= 1;
                rect.top += inset;
                rect.bottom -= inset;
            }
        }
        WM_NCPAINT | WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE => paint_field(hwnd, single_line),
        _ => {}
    }
    result
}

fn paint_field(hwnd: HWND, single_line: bool) {
    let palette = Palette::current();
    unsafe {
        let dc = GetWindowDC(hwnd);
        if dc.is_null() {
            return;
        }
        let mut window = RECT::default();
        GetWindowRect(hwnd, &mut window);
        let rect = RECT {
            left: 0,
            top: 0,
            right: window.right - window.left,
            bottom: window.bottom - window.top,
        };
        let disabled = IsWindowEnabled(hwnd) == 0;
        let border = if GetFocus() == hwnd {
            palette.accent
        } else if disabled {
            palette.line
        } else {
            palette.outline
        };
        if single_line {
            let mut client = RECT::default();
            let mut origin = POINT::default();
            GetClientRect(hwnd, &mut client);
            ClientToScreen(hwnd, &mut origin);
            let x = origin.x - window.left;
            let y = origin.y - window.top;
            ExcludeClipRect(dc, x, y, x + client.right, y + client.bottom);
            fill(dc, rect, palette.paper);
            let background = if disabled {
                palette.disabled
            } else {
                palette.field
            };
            rounded(dc, rect, background, border, scaled(hwnd, 7));
        } else {
            SetDCBrushColor(dc, border);
            FrameRect(dc, &rect, GetStockObject(DC_BRUSH));
        }
        ReleaseDC(hwnd, dc);
    }
}
