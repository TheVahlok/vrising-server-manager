#![windows_subsystem = "windows"]

mod api;
mod auto_shutdown;
mod items;
mod manager;
mod nat;
mod players;
mod process;
mod rcon;
mod steamcmd;
mod tray;
mod tunnel;
mod update_install;
mod updates;
mod world_settings;

use api::State;
use manager::{Manager, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};
use tao::{
    dpi::{LogicalSize, PhysicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::{IconExtWindows, WindowBuilderExtWindows, WindowExtWindows},
    window::{Icon, ResizeDirection, Theme, WindowBuilder},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::{
        FindWindowW, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING,
        MB_SETFOREGROUND, MB_YESNO, MessageBoxW, SW_RESTORE, SW_SHOW, SetForegroundWindow,
        ShowWindow,
    },
};
use wry::{
    WebContext, WebViewBuilder, WebViewBuilderExtWindows,
    http::{Request, Response, StatusCode},
};

const TITLE: &str = "V Rising · Gestor de servidores";
const APP_ORIGIN: &str = "http://vrmanager.localhost";

#[derive(Deserialize)]
struct Call {
    id: u64,
    path: String,
    #[serde(default)]
    data: Option<Value>,
}

#[derive(Serialize)]
struct Answer {
    id: u64,
    result: Option<Value>,
    error: Option<String>,
}

impl Answer {
    fn new(id: u64, result: Result<Value>) -> Self {
        match result {
            Ok(value) => Self {
                id,
                result: Some(value),
                error: None,
            },
            Err(error) => Self {
                id,
                result: None,
                error: Some(error.to_string()),
            },
        }
    }
}

enum UiEvent {
    Answer(Answer),
    PickFolder(u64),
    PickFile(u64),
    InstallUpdate(u64),
    VerifyUpdate,
    UpdatePrepared(u64, Result<update_install::Prepared>),
    TrayOpen,
    TrayExit,
    TrayIconFailed,
    WinControl(u64, String),
    WinResize(u64, ResizeDirection),
}

struct InstanceLock(HANDLE);
impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--tunnel-helper") {
        let result = args
            .get(1)
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("Falta el archivo de sesión del túnel."))
            .and_then(|spec| {
                tunnel::helper_main(&spec).map_err(|error| io::Error::other(error.to_string()))
            });
        return match result {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                use std::io::Write;
                let _ = writeln!(io::stderr(), "{error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if args.first().is_some_and(|arg| arg == "--a2s-check") {
        // Make stdout visible when run directly from cmd/PowerShell (subsystem is windows).
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(0xFFFF_FFFF);
        }
        let probe = args
            .get(1)
            .and_then(|host| host.to_str())
            .zip(args.get(2).and_then(|port| port.to_str()))
            .map(|(host, port)| (host, port.parse::<u16>().unwrap_or(0)))
            .map(|(host, port)| nat::a2s_info_probe(host, port, std::time::Duration::from_secs(5)));
        return match probe {
            Some(Ok(value)) => {
                println!("{value}");
                std::process::ExitCode::SUCCESS
            }
            Some(Err(error)) => {
                println!(
                    "{}",
                    json!({"scope": "query", "reachable": false, "error": error.to_string(), "message": "No respondió el puerto de consulta (A2S_INFO) desde esta red. Esto no dice nada sobre el puerto de juego."})
                );
                std::process::ExitCode::FAILURE
            }
            None => {
                eprintln!("Uso: --a2s-check <host> <queryPort>");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if args.first().is_some_and(|arg| arg == "--stop-helper") {
        let result = args
            .get(1)
            .and_then(|id| id.to_str())
            .and_then(|id| id.parse().ok())
            .zip(args.get(2))
            .ok_or_else(|| io::Error::other("Proceso o ejecutable inválido."))
            .and_then(|(pid, executable)| process::stop_helper(pid, Path::new(executable)));
        if let Err(error) = result {
            use std::io::Write;
            let _ = writeln!(io::stderr(), "{error}");
            return std::process::ExitCode::FAILURE;
        }
        return std::process::ExitCode::SUCCESS;
    }

    let override_home = args
        .windows(2)
        .find(|pair| pair[0] == "--data")
        .map(|pair| PathBuf::from(&pair[1]));
    if args.first().is_some_and(|arg| arg == "--apply-update") {
        return match update_install::apply(&args[1..], override_home.as_deref()) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                message(
                    std::ptr::null_mut(),
                    &format!("No se pudo instalar la actualización.\n\n{error}"),
                    MB_ICONERROR,
                );
                std::process::ExitCode::FAILURE
            }
        };
    }
    let isolated = override_home.is_some();
    let startup = update_install::Startup::read(&args);
    let home = override_home.or_else(|| {
        env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("VRisingServerManager"))
    });
    let result = home
        .ok_or_else(|| io::Error::other("No se encontró LocalAppData.").into())
        .and_then(|home| run(home, isolated, startup.clone()));
    if let Err(error) = result {
        if !startup.awaiting_confirmation() {
            message(
                std::ptr::null_mut(),
                &format!("No se pudo abrir el gestor.\n\n{error}"),
                MB_ICONERROR,
            );
        }
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn message(owner: windows_sys::Win32::Foundation::HWND, text: &str, icon: u32) {
    unsafe {
        MessageBoxW(owner, wide(text).as_ptr(), wide(TITLE).as_ptr(), icon);
    }
}

fn lock_instance() -> Result<Option<InstanceLock>> {
    let name = wide("Local\\VRisingServerManagerDesktop");
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    let status = unsafe { GetLastError() };
    if handle.is_null() {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    let lock = InstanceLock(handle);
    if status == ERROR_ALREADY_EXISTS {
        let window = unsafe { FindWindowW(std::ptr::null(), wide(TITLE).as_ptr()) };
        if !window.is_null() {
            unsafe {
                ShowWindow(window, SW_SHOW);
                ShowWindow(window, SW_RESTORE);
                SetForegroundWindow(window);
            }
        }
        return Ok(None);
    }
    Ok(Some(lock))
}

fn run(home: PathBuf, isolated: bool, startup: update_install::Startup) -> Result<()> {
    let lock = if isolated {
        None
    } else {
        let Some(lock) = lock_instance()? else {
            return Ok(());
        };
        Some(lock)
    };
    let state: State = Arc::new(Mutex::new(Manager::open(home.clone())?));
    auto_shutdown::spawn_scheduler(Arc::clone(&state));
    let event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    const APP_ICON: u16 = 1;
    let window = WindowBuilder::new()
        .with_title(TITLE)
        .with_window_icon(Icon::from_resource(APP_ICON, Some(PhysicalSize::new(16, 16))).ok())
        .with_taskbar_icon(Icon::from_resource(APP_ICON, None).ok())
        .with_decorations(false)
        .with_visible(false)
        .with_inner_size(LogicalSize::new(1240.0, 800.0))
        .with_min_inner_size(LogicalSize::new(720.0, 560.0))
        .with_theme(Some(Theme::Dark))
        .build(&event_loop)?;
    let mut context = WebContext::new(Some(home.join("WebView2")));
    let tray = tray::TrayIcon::install(event_loop.create_proxy(), window.hinstance() as _).ok();
    let request_proxy = event_loop.create_proxy();
    let request_state = Arc::clone(&state);
    let available = Arc::new(Mutex::new(None::<updates::Update>));
    let update_state = Arc::clone(&available);
    let mut installing = false;
    let install_proxy = event_loop.create_proxy();
    let webview_builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_url("vrmanager://localhost/")
        .with_background_color((18, 9, 16, 255))
        .with_devtools(cfg!(debug_assertions))
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        .with_navigation_handler(|url| {
            url == format!("{APP_ORIGIN}/") || url == "vrmanager://localhost/"
        })
        .with_custom_protocol("vrmanager".into(), |_id, request| asset(&request))
        .with_ipc_handler(move |request| {
            if request.uri().host() != Some("vrmanager.localhost")
                || request.body().len() > 256 * 1024
            {
                return;
            }
            let Ok(call) = serde_json::from_str::<Call>(request.body()) else {
                return;
            };
            if call.path == "pick-folder" {
                let _ = request_proxy.send_event(UiEvent::PickFolder(call.id));
                return;
            }
            if call.path == "pick-file" {
                let _ = request_proxy.send_event(UiEvent::PickFile(call.id));
                return;
            }
            if call.path == "updates/install" {
                let _ = request_proxy.send_event(UiEvent::InstallUpdate(call.id));
                return;
            }
            if matches!(
                call.path.as_str(),
                "window/minimize" | "window/toggle-max" | "window/close" | "window/drag" | "window/state"
            ) {
                let _ = request_proxy.send_event(UiEvent::WinControl(call.id, call.path));
                return;
            }
            if call.path == "window/resize" {
                let direction = match call
                    .data
                    .as_ref()
                    .and_then(|data| data.get("dir"))
                    .and_then(|value| value.as_str())
                {
                    Some("East") => Some(ResizeDirection::East),
                    Some("North") => Some(ResizeDirection::North),
                    Some("NorthEast") => Some(ResizeDirection::NorthEast),
                    Some("NorthWest") => Some(ResizeDirection::NorthWest),
                    Some("South") => Some(ResizeDirection::South),
                    Some("SouthEast") => Some(ResizeDirection::SouthEast),
                    Some("SouthWest") => Some(ResizeDirection::SouthWest),
                    Some("West") => Some(ResizeDirection::West),
                    _ => None,
                };
                match direction {
                    Some(dir) => {
                        let _ = request_proxy.send_event(UiEvent::WinResize(call.id, dir));
                    }
                    None => {
                        let _ = request_proxy.send_event(UiEvent::Answer(Answer::new(
                            call.id,
                            Err(io::Error::other("Dirección de redimensión inválida.").into()),
                        )));
                    }
                }
                return;
            }
            let startup = startup.clone();
            let state = Arc::clone(&request_state);
            let update_state = Arc::clone(&update_state);
            let proxy = request_proxy.clone();
            thread::spawn(move || {
                if call.path == "updates/check" {
                    let checked = updates::check().and_then(|update| {
                        let info = update.as_ref().map(updates::Update::info);
                        *update_state
                            .lock()
                            .map_err(|_| io::Error::other("Reiniciá el gestor."))? = update;
                        Ok(json!({"current":updates::CURRENT,"update":info}))
                    });
                    let _ = proxy.send_event(UiEvent::Answer(Answer::new(call.id, checked)));
                    return;
                }
                if call.path == "updates/version" {
                    let _ = proxy.send_event(UiEvent::Answer(Answer::new(
                        call.id,
                        Ok(json!(updates::CURRENT)),
                    )));
                    return;
                }
                if call.path == "updates/started" {
                    let result = startup.started().map(|status| json!(status));
                    let _ = proxy.send_event(UiEvent::Answer(Answer::new(call.id, result)));
                    return;
                }
                let method = if call.data.is_some() { "POST" } else { "GET" };
                let answer = Answer::new(
                    call.id,
                    api::dispatch(
                        &state,
                        method,
                        &format!("/api/{}", call.path),
                        call.data.unwrap_or_default(),
                    ),
                );
                let _ = proxy.send_event(UiEvent::Answer(answer));
            });
        });

    let webview = with_debug_browser_args(webview_builder).build(&window)?;
    window.set_visible(true);
    event_loop.run(move |event, _, control_flow| {
        let _ = &lock;
        let _ = &context;
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                request_close(&window, &tray, installing, &state, control_flow);
            }
            Event::UserEvent(UiEvent::TrayOpen) => {
                restore_panel(&window);
            }
            Event::UserEvent(UiEvent::TrayExit) => {
                if installing || state.lock().is_ok_and(|manager| !manager.jobs.is_empty()) {
                    restore_panel(&window);
                    message(
                        window.hwnd() as _,
                        "Hay una operación en curso. Esperá a que termine para cerrar el panel.",
                        MB_ICONINFORMATION,
                    );
                } else if confirm_exit_with_auto_shutdown(&window, &state) {
                    if let Some(icon) = &tray {
                        icon.remove();
                    }
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UiEvent::TrayIconFailed) => {
                if tray::window_is_hidden(window.hwnd() as _) {
                    restore_panel(&window);
                    message(
                        window.hwnd() as _,
                        "No se pudo restaurar el icono en el área de notificación de Windows; el panel se mostró de nuevo para que sigas teniendo acceso.",
                        MB_ICONINFORMATION,
                    );
                }
            }
            Event::UserEvent(UiEvent::WinControl(id, action)) => {
                match action.as_str() {
                    "window/minimize" => window.set_minimized(true),
                    "window/toggle-max" => {
                        let next = !window.is_maximized();
                        window.set_maximized(next);
                    }
                    "window/drag" => {
                        let _ = window.drag_window();
                    }
                    "window/close" => {
                        request_close(&window, &tray, installing, &state, control_flow);
                    }
                    _ => {}
                }
                if !matches!(*control_flow, ControlFlow::Exit) {
                    answer(
                        &webview,
                        Answer::new(id, Ok(json!({"maximized": window.is_maximized()}))),
                    );
                }
            }
            Event::UserEvent(UiEvent::WinResize(id, direction)) => {
                if !window.is_maximized() {
                    let _ = window.drag_resize_window(direction);
                }
                answer(&webview, Answer::new(id, Ok(Value::Null)));
            }
            Event::UserEvent(UiEvent::PickFolder(id)) => {
                let path = rfd::FileDialog::new()
                    .set_parent(&window)
                    .set_title("Elegir carpeta")
                    .pick_folder();
                answer(
                    &webview,
                    Answer::new(id, Ok(json!(path.map(|path| manager::display_path(&path))))),
                );
            }
            Event::UserEvent(UiEvent::PickFile(id)) => {
                let path = rfd::FileDialog::new()
                    .set_parent(&window)
                    .set_title("Elegir ejecutable del túnel")
                    .add_filter("Ejecutable de Windows", &["exe"])
                    .pick_file();
                answer(
                    &webview,
                    Answer::new(id, Ok(json!(path.map(|path| manager::display_path(&path))))),
                );
            }
            Event::UserEvent(UiEvent::InstallUpdate(id)) => {
                let result = (|| -> Result<updates::Update> {
                    if installing {
                        return Err(io::Error::other("Ya hay una actualización en curso.").into());
                    }
                    ensure_update_idle(&state)?;
                    available
                        .lock()
                        .map_err(|_| io::Error::other("Reiniciá el gestor."))?
                        .clone()
                        .ok_or_else(|| {
                            io::Error::other("Buscá una actualización disponible primero.").into()
                        })
                })();
                match result {
                    Ok(update) => {
                        installing = true;
                        let proxy = install_proxy.clone();
                        thread::spawn(move || {
                            let prepared = update_install::Prepared::download(update, || {
                                let _ = proxy.send_event(UiEvent::VerifyUpdate);
                            });
                            let _ = proxy.send_event(UiEvent::UpdatePrepared(id, prepared));
                        });
                    }
                    Err(error) => answer(&webview, Answer::new(id, Err(error))),
                }
            }
            Event::UserEvent(UiEvent::VerifyUpdate) => {
                let _ = webview.evaluate_script("showUpdateVerification()");
            }
            Event::UserEvent(UiEvent::UpdatePrepared(id, prepared)) => {
                let result = prepared.and_then(|prepared| {
                    ensure_update_idle(&state)?;
                    prepared.launch(isolated.then_some(&home))
                });
                match result {
                    Ok(()) => {
                        answer(&webview, Answer::new(id, Ok(Value::Null)));
                        if let Some(icon) = &tray {
                            icon.remove();
                        }
                        // Auto-update helper waits for this process to exit before replacing the exe.
                        *control_flow = ControlFlow::Exit;
                    }
                    Err(error) => {
                        installing = false;
                        answer(&webview, Answer::new(id, Err(error)));
                    }
                }
            }
            Event::UserEvent(UiEvent::Answer(reply)) => answer(&webview, reply),
            Event::LoopDestroyed => {
                if let Some(icon) = &tray {
                    icon.remove();
                }
            }
            _ => {}
        }
    })
}

fn restore_panel(window: &tao::window::Window) {
    tray::restore_window(window.hwnd() as _);
    window.set_focus();
}

// Shared by Alt+F4 / native WM_CLOSE and the custom frameless close button: X hides to tray
// (servers and jobs keep running) or falls back to the original guarded close.
fn request_close(
    window: &tao::window::Window,
    tray: &Option<tray::TrayIcon>,
    installing: bool,
    state: &State,
    control_flow: &mut ControlFlow,
) {
    if tray.as_ref().is_some_and(|icon| icon.ensure_icon()) {
        // Closing (X / Alt+F4) hides the panel; jobs and servers keep running.
        if !tray::hide_window(window.hwnd() as _) {
            message(
                window.hwnd() as _,
                "No se pudo ocultar el panel en el área de notificación de Windows.",
                MB_ICONINFORMATION,
            );
        }
    } else if installing || state.lock().is_ok_and(|manager| !manager.jobs.is_empty()) {
        // No tray return path: keep the original guarded-close behavior.
        message(
            window.hwnd() as _,
            "Hay una operación en curso. Esperá a que termine para cerrar el panel.",
            MB_ICONINFORMATION,
        );
    } else if confirm_exit_with_auto_shutdown(window, state) {
        if let Some(icon) = tray {
            icon.remove();
        }
        *control_flow = ControlFlow::Exit;
    }
}

/// Returns true when the process may exit now. If an auto-shutdown is pending, asks for
/// explicit confirmation explaining that exiting cancels it and letting the user cancel exit.
fn confirm_exit_with_auto_shutdown(window: &tao::window::Window, state: &State) -> bool {
    let pending = state
        .lock()
        .map(|manager| manager.has_pending_auto_shutdowns())
        .unwrap_or(false);
    if !pending {
        return true;
    }
    restore_panel(window);
    let answer = unsafe {
        MessageBoxW(
            window.hwnd() as _,
            wide(
                "Hay un apagado automático programado.\n\n\
                Si salís del gestor ahora, ese apagado se cancelará y el servidor seguirá encendido. \
                (Con la X de la ventana el gestor sólo se oculta en la bandeja y el apagado se cumple igual.)\n\n\
                ¿Querés cancelar el apagado automático y salir del gestor?\n\n\
                Sí = cancelar el apagado y salir.\n\
                No = no salir y mantener el apagado programado.",
            )
            .as_ptr(),
            wide(TITLE).as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        )
    };
    if answer == IDYES {
        auto_shutdown::cancel_all_for_exit(state);
        true
    } else {
        false
    }
}

fn ensure_update_idle(state: &State) -> Result<()> {
    let manager = state
        .lock()
        .map_err(|_| io::Error::other("Reiniciá el gestor."))?;
    if !manager.jobs.is_empty() {
        return Err(io::Error::other(
            "Esperá a que termine la operación del servidor y volvé a intentar.",
        )
        .into());
    }
    if manager.has_pending_auto_shutdowns() {
        return Err(io::Error::other(
            "Hay un apagado automático programado. Cancelalo antes de instalar la actualización del gestor para que no quede sin efecto.",
        )
        .into());
    }
    // Tunnel helpers run the manager executable image and stay alive with active servers even
    // if the panel closes; block self-update until they exit cleanly to avoid replacing a busy binary.
    if manager.has_active_tunnel_helpers() {
        return Err(io::Error::other(
            "Hay un cliente de túnel activo que usa este programa. Para instalar la actualización, detené la instancia (eso cierra su túnel; la partida no se borra) y volvé a intentar.",
        )
        .into());
    }
    Ok(())
}

fn answer(webview: &wry::WebView, reply: Answer) {
    if let Ok(payload) = serde_json::to_string(&reply) {
        let _ = webview.evaluate_script(&format!("window.receiveDesktopReply({payload})"));
    }
}

// Optional CDP debugging for isolated UI tests; compiled out of release builds.
#[cfg(debug_assertions)]
fn with_debug_browser_args(builder: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    if let Ok(extra_args) = env::var("VRISING_MANAGER_DEBUG_ARGS") {
        use wry::WebViewBuilderExtWindows;
        return builder.with_additional_browser_args(format!(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra_args}"
        ));
    }
    builder
}

#[cfg(not(debug_assertions))]
fn with_debug_browser_args(builder: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    builder
}

fn asset(request: &Request<Vec<u8>>) -> Response<std::borrow::Cow<'static, [u8]>> {
    let (status, kind, content): (_, _, &'static [u8]) = match request.uri().path() {
        "/" => (
            StatusCode::OK,
            "text/html; charset=utf-8",
            include_bytes!("../ui/index.html"),
        ),
        "/app.js" => (
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_bytes!("../ui/app.js"),
        ),
        "/world.js" => (
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_bytes!("../ui/world.js"),
        ),
        "/items.js" => (
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_bytes!("../ui/items.js"),
        ),
        "/players.js" => (
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_bytes!("../ui/players.js"),
        ),
        "/teleport.js" => (
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_bytes!("../ui/teleport.js"),
        ),
        "/world-settings.json" => (
            StatusCode::OK,
            "application/json; charset=utf-8",
            include_bytes!("../ui/world-settings.json"),
        ),
        "/style.css" => (
            StatusCode::OK,
            "text/css; charset=utf-8",
            include_bytes!("../ui/style.css"),
        ),
        "/tokens.css" => (
            StatusCode::OK,
            "text/css; charset=utf-8",
            include_bytes!("../ui/tokens.css"),
        ),
        "/icons.js" => (
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_bytes!("../ui/icons.js"),
        ),
        "/fonts/InstrumentSans-Variable.ttf" => (
            StatusCode::OK,
            "font/ttf",
            include_bytes!("../ui/fonts/InstrumentSans-Variable.ttf"),
        ),
        "/fonts/Cinzel-Variable.ttf" => (
            StatusCode::OK,
            "font/ttf",
            include_bytes!("../ui/fonts/Cinzel-Variable.ttf"),
        ),
        "/assets/hero-carmesi.jpg" => (
            StatusCode::OK,
            "image/jpeg",
            include_bytes!("../ui/assets/hero-carmesi.jpg"),
        ),
        "/licenses.txt" => (
            StatusCode::OK,
            "text/plain; charset=utf-8",
            include_bytes!("../ui/licenses.txt"),
        ),
        _ => (StatusCode::NOT_FOUND, "text/plain", b"Recurso inexistente."),
    };
    Response::builder()
        .status(status)
        .header("Content-Type", kind)
        .header("X-Content-Type-Options", "nosniff")
        .header(
            "Content-Security-Policy",
            "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        )
        .body(content.into())
        .unwrap()
}

#[cfg(test)]
mod ui_asset_tests {
    use super::*;

    #[test]
    fn index_assets_are_served_with_strict_csp_and_no_inline_code() {
        let html = include_str!("../ui/index.html");
        assert!(!html.contains(" style="), "HTML must not rely on inline style attributes");

        let mut referenced = Vec::new();
        for attr in ["src=\"/", "href=\"/"] {
            let mut rest = html;
            while let Some(pos) = rest.find(attr) {
                let after = &rest[pos + attr.len()..];
                if let Some(end) = after.find('"') {
                    referenced.push(format!("/{}", &after[..end]));
                    rest = &after[end..];
                } else {
                    break;
                }
            }
        }
        assert!(referenced.len() >= 8, "expected bundled scripts, styles and images: {referenced:?}");
        for path in referenced {
            let request = Request::builder()
                .uri(format!("{APP_ORIGIN}{path}"))
                .body(Vec::new())
                .unwrap();
            let response = asset(&request);
            assert_eq!(response.status(), StatusCode::OK, "asset route missing: {path}");
            let csp = response
                .headers()
                .get("Content-Security-Policy")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            assert!(csp.contains("default-src 'self'") && !csp.contains("unsafe-inline"), "CSP weakened: {csp}");
            assert!(response.headers().get("Content-Type").is_some());
        }
    }
}
