use crate::UiEvent;
use std::{
    io,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::Mutex,
};
use tao::event_loop::EventLoopProxy;
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
    UI::{
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
            DestroyWindow, GetCursorPos, GetSystemMetrics, HICON, IMAGE_ICON, IsWindowVisible,
            LR_DEFAULTCOLOR, LR_SHARED, LoadIconW, LoadImageW, MF_STRING, PostMessageW,
            RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SW_HIDE, SW_RESTORE,
            SW_SHOW, SetForegroundWindow, ShowWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
            TPM_RIGHTBUTTON, TrackPopupMenu, UnregisterClassW, WM_APP, WM_CONTEXTMENU,
            WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
        },
    },
};

const APP_ICON_RESOURCE: usize = 1;
const TRAY_UID: u32 = 1;
const WM_TRAYICON: u32 = WM_APP + 0x21;
const NIN_KEYSELECT: u32 = 0x0401;
const MENU_OPEN: usize = 1;
const MENU_EXIT: usize = 2;
const TRAY_CLASS_NAME: &str = "VRisingServerManagerTrayIcon";
const TRAY_TIP: &str = "V Rising · Gestor de servidores";

struct SharedState {
    proxy: EventLoopProxy<UiEvent>,
    hwnd: isize,
    icon: isize,
    instance: isize,
    taskbar_created: u32,
}

struct Snapshot {
    hwnd: HWND,
    icon: HICON,
}

static STATE: Mutex<Option<SharedState>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayAction {
    Open,
    Menu,
}

fn callback_action(lparam: isize) -> Option<TrayAction> {
    // NOTIFYICON_VERSION_4 puts the event in the low word (high word is the icon id);
    // classic mode puts the mouse message itself in lParam. Masking the low word handles both.
    let event = (lparam as usize & 0xFFFF) as u32;
    match event {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT => Some(TrayAction::Open),
        WM_RBUTTONUP | WM_CONTEXTMENU => Some(TrayAction::Menu),
        _ => None,
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn state_snapshot() -> Option<Snapshot> {
    STATE.lock().ok().and_then(|state| {
        state.as_ref().map(|shared| Snapshot {
            hwnd: shared.hwnd as HWND,
            icon: shared.icon as HICON,
        })
    })
}

fn proxy_clone() -> Option<EventLoopProxy<UiEvent>> {
    STATE
        .lock()
        .ok()
        .and_then(|state| state.as_ref().map(|shared| shared.proxy.clone()))
}

fn send_event(event: UiEvent) {
    if let Some(proxy) = proxy_clone() {
        let _ = proxy.send_event(event);
    }
}

pub struct TrayIcon {
    hwnd: isize,
}

impl TrayIcon {
    pub fn install(proxy: EventLoopProxy<UiEvent>, instance: HINSTANCE) -> io::Result<Self> {
        if STATE.lock().ok().is_some_and(|state| state.is_some()) {
            return Err(io::Error::other("El icono de notificación ya está creado."));
        }
        let class_name = wide(TRAY_CLASS_NAME);
        let (hwnd, icon) = {
            let mut class: WNDCLASSW = unsafe { zeroed() };
            class.lpfnWndProc = Some(window_proc);
            class.hInstance = instance;
            class.lpszClassName = class_name.as_ptr();
            let registered = unsafe { RegisterClassW(&class) };
            if registered == 0 {
                return Err(io::Error::last_os_error());
            }
            // Hidden top-level window with a null title (never matched by the main window's
            // FindWindowW(TITLE) lookup). It receives the TaskbarCreated broadcast.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                )
            };
            if hwnd.is_null() {
                let error = io::Error::last_os_error();
                unsafe {
                    UnregisterClassW(class_name.as_ptr(), instance);
                }
                return Err(error);
            }
            let cx = {
                let value = unsafe { GetSystemMetrics(SM_CXSMICON) };
                if value > 0 { value } else { 16 }
            };
            let cy = {
                let value = unsafe { GetSystemMetrics(SM_CYSMICON) };
                if value > 0 { value } else { 16 }
            };
            let mut loaded = unsafe {
                LoadImageW(
                    instance,
                    APP_ICON_RESOURCE as *const u16,
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_DEFAULTCOLOR | LR_SHARED,
                )
            };
            if loaded.is_null() {
                loaded = unsafe { LoadIconW(instance, APP_ICON_RESOURCE as *const u16) };
            }
            if loaded.is_null() {
                let error = io::Error::last_os_error();
                unsafe {
                    DestroyWindow(hwnd);
                    UnregisterClassW(class_name.as_ptr(), instance);
                }
                return Err(error);
            }
            (hwnd, loaded as HICON)
        };
        let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        {
            let mut state = STATE
                .lock()
                .map_err(|_| io::Error::other("Estado del icono de notificación no disponible."))?;
            *state = Some(SharedState {
                proxy,
                hwnd: hwnd as isize,
                icon: icon as isize,
                instance: instance as isize,
                taskbar_created,
            });
        }
        let tray = Self {
            hwnd: hwnd as isize,
        };
        // Failure to add the icon is not fatal: the main window stays accessible and
        // CloseRequested falls back to normal close behavior until the icon can be added.
        tray.ensure_icon();
        Ok(tray)
    }

    pub fn ensure_icon(&self) -> bool {
        let Some(snapshot) = state_snapshot() else {
            return false;
        };
        if snapshot.hwnd as isize != self.hwnd {
            return false;
        }
        // Snapshot taken under a short lock; Win32 calls happen with the lock released
        // because shell/window callbacks may re-enter window_proc.
        sync_icon(snapshot.hwnd, snapshot.icon)
    }

    pub fn remove(&self) {
        let shared = match STATE.lock() {
            Ok(mut state) => {
                if state.as_ref().is_some_and(|item| item.hwnd == self.hwnd) {
                    state.take()
                } else {
                    None
                }
            }
            Err(_) => None,
        };
        let Some(shared) = shared else {
            return;
        };
        // Lock released before DestroyWindow: WM_DESTROY/WM_NCDESTROY enter window_proc synchronously.
        delete_icon(shared.hwnd as HWND);
        unsafe {
            DestroyWindow(shared.hwnd as HWND);
            let class_name = wide(TRAY_CLASS_NAME);
            UnregisterClassW(class_name.as_ptr(), shared.instance as HINSTANCE);
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

fn notify_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAYICON;
    data.hIcon = icon;
    for (slot, unit) in data.szTip.iter_mut().zip(TRAY_TIP.encode_utf16()) {
        *slot = unit;
    }
    data
}

fn delete_icon(hwnd: HWND) {
    let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

// Ensures the icon is currently registered with the shell (also after an Explorer restart).
fn sync_icon(hwnd: HWND, icon: HICON) -> bool {
    let data = notify_data(hwnd, icon);
    let modified = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    if modified != 0 {
        return true;
    }
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    if added == 0 {
        return false;
    }
    let mut version: NOTIFYICONDATAW = unsafe { zeroed() };
    version.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    version.hWnd = hwnd;
    version.uID = TRAY_UID;
    version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    unsafe {
        // Version 4 enables NIN_SELECT / NIN_KEYSELECT keyboard activation; classic messages
        // still work if the shell keeps the earlier version.
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &version);
    }
    true
}

fn menu_position(v4_context_menu: bool, wparam: WPARAM) -> (i32, i32) {
    if v4_context_menu && wparam != 0 {
        let x = (wparam & 0xFFFF) as u16 as i16 as i32;
        let y = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
        return (x, y);
    }
    let mut point = POINT { x: 0, y: 0 };
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    (point.x, point.y)
}

unsafe fn show_menu(hwnd: HWND, x: i32, y: i32) {
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    let open = wide("Abrir gestor");
    let exit = wide("Salir del gestor");
    unsafe {
        AppendMenuW(menu, MF_STRING, MENU_OPEN, open.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, exit.as_ptr());
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN,
            x,
            y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        let command = command as usize;
        if command == MENU_OPEN {
            send_event(UiEvent::TrayOpen);
        } else if command == MENU_EXIT {
            send_event(UiEvent::TrayExit);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_TRAYICON {
        let event_word = (lparam as usize & 0xFFFF) as u32;
        match callback_action(lparam) {
            Some(TrayAction::Open) => send_event(UiEvent::TrayOpen),
            Some(TrayAction::Menu) => {
                let (x, y) = menu_position(event_word == WM_CONTEXTMENU, wparam);
                unsafe {
                    show_menu(hwnd, x, y);
                }
            }
            None => {}
        }
        return 0;
    }
    let taskbar_created = STATE
        .lock()
        .ok()
        .and_then(|state| state.as_ref().map(|shared| shared.taskbar_created))
        .unwrap_or(0);
    if taskbar_created != 0 && message == taskbar_created {
        // Explorer (re)started: re-add our icon if it was lost. Snapshot under a short lock,
        // call the shell with the lock released, then notify the main loop on failure.
        let restored = match state_snapshot() {
            Some(snapshot) => sync_icon(snapshot.hwnd, snapshot.icon),
            None => true,
        };
        if !restored {
            send_event(UiEvent::TrayIconFailed);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

pub fn window_is_hidden(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) == 0 }
}

pub fn hide_window(hwnd: HWND) -> bool {
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
        IsWindowVisible(hwnd) == 0
    }
}

pub fn restore_window(hwnd: HWND) {
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        ShowWindow(hwnd, SW_RESTORE);
        SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_callback_maps_mouse_and_keyboard_activation() {
        assert_eq!(
            callback_action(WM_LBUTTONUP as isize),
            Some(TrayAction::Open)
        );
        assert_eq!(
            callback_action((NIN_SELECT | (TRAY_UID << 16)) as isize),
            Some(TrayAction::Open)
        );
        assert_eq!(
            callback_action((NIN_KEYSELECT | (TRAY_UID << 16)) as isize),
            Some(TrayAction::Open)
        );
        assert_eq!(
            callback_action(WM_LBUTTONDBLCLK as isize),
            Some(TrayAction::Open)
        );
        assert_eq!(
            callback_action(WM_RBUTTONUP as isize),
            Some(TrayAction::Menu)
        );
        assert_eq!(
            callback_action(WM_CONTEXTMENU as isize),
            Some(TrayAction::Menu)
        );
        assert_eq!(callback_action(WM_NULL as isize), None);
    }

    #[test]
    fn menu_uses_v4_coordinates_or_cursor_fallback() {
        let packed = (300usize & 0xFFFF) | ((400usize & 0xFFFF) << 16);
        assert_eq!(menu_position(true, packed), (300, 400));
        // Classic callback ignores wParam as coordinates and falls back to GetCursorPos.
        let (x, y) = menu_position(false, packed);
        assert!(x.abs() < 100_000 && y.abs() < 100_000);
    }
}
