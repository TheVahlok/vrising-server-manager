#![windows_subsystem = "windows"]

mod api;
mod manager;
mod process;
mod rcon;
mod updates;
mod world_settings;

use api::State;
use manager::{Manager, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::WindowExtWindows,
    window::{Theme, WindowBuilder},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::{
        FindWindowW, MB_ICONERROR, MB_ICONINFORMATION, MessageBoxW, SW_RESTORE,
        SetForegroundWindow, ShowWindow,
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
    SaveUpdate(u64),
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
    let isolated = override_home.is_some();
    let home = override_home.or_else(|| {
        env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("VRisingServerManager"))
    });
    let result = home
        .ok_or_else(|| io::Error::other("No se encontró LocalAppData.").into())
        .and_then(|home| run(home, isolated));
    if let Err(error) = result {
        message(
            std::ptr::null_mut(),
            &format!("No se pudo abrir el gestor.\n\n{error}"),
            MB_ICONERROR,
        );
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
                ShowWindow(window, SW_RESTORE);
                SetForegroundWindow(window);
            }
        }
        return Ok(None);
    }
    Ok(Some(lock))
}

fn run(home: PathBuf, isolated: bool) -> Result<()> {
    let lock = if isolated {
        None
    } else {
        let Some(lock) = lock_instance()? else {
            return Ok(());
        };
        Some(lock)
    };
    let state: State = Arc::new(Mutex::new(Manager::open(home.clone())?));
    let event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title(TITLE)
        .with_visible(false)
        .with_inner_size(LogicalSize::new(1190.0, 790.0))
        .with_min_inner_size(LogicalSize::new(650.0, 520.0))
        .with_theme(Some(Theme::Dark))
        .build(&event_loop)?;
    let mut context = WebContext::new(Some(home.join("WebView2")));
    let request_proxy = event_loop.create_proxy();
    let request_state = Arc::clone(&state);
    let available = Arc::new(Mutex::new(None::<updates::Update>));
    let update_state = Arc::clone(&available);
    let downloading = Arc::new(AtomicBool::new(false));
    let download_proxy = event_loop.create_proxy();
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url("vrmanager://localhost/")
        .with_background_color((20, 15, 19, 255))
        .with_devtools(false)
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
            if call.path == "updates/download" {
                let _ = request_proxy.send_event(UiEvent::SaveUpdate(call.id));
                return;
            }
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
        })
        .build(&window)?;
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
                if downloading.load(Ordering::Acquire)
                    || state.lock().is_ok_and(|manager| !manager.jobs.is_empty())
                {
                    message(
                        window.hwnd() as _,
                        "Hay una operación en curso. Esperá a que termine para cerrar el panel.",
                        MB_ICONINFORMATION,
                    );
                } else {
                    *control_flow = ControlFlow::Exit;
                }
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
            Event::UserEvent(UiEvent::SaveUpdate(id)) => {
                let update = available.lock().ok().and_then(|update| update.clone());
                match update {
                    Some(update) if !downloading.load(Ordering::Acquire) => {
                        let destination = rfd::FileDialog::new()
                            .set_parent(&window)
                            .set_title("Guardar actualización")
                            .set_file_name(update.filename())
                            .add_filter("Paquete ZIP", &["zip"])
                            .save_file();
                        if let Some(destination) = destination {
                            let downloading = Arc::clone(&downloading);
                            downloading.store(true, Ordering::Release);
                            let proxy = download_proxy.clone();
                            thread::spawn(move || {
                                let result = update.download(&destination);
                                downloading.store(false, Ordering::Release);
                                let _ = proxy.send_event(UiEvent::Answer(Answer::new(id, result)));
                            });
                        } else {
                            answer(&webview, Answer::new(id, Ok(Value::Null)));
                        }
                    }
                    _ => answer(
                        &webview,
                        Answer::new(
                            id,
                            Err(io::Error::other(
                                "Buscá una actualización disponible antes de descargar.",
                            )
                            .into()),
                        ),
                    ),
                }
            }
            Event::UserEvent(UiEvent::Answer(reply)) => answer(&webview, reply),
            _ => {}
        }
    })
}

fn answer(webview: &wry::WebView, reply: Answer) {
    if let Ok(payload) = serde_json::to_string(&reply) {
        let _ = webview.evaluate_script(&format!("window.receiveDesktopReply({payload})"));
    }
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
