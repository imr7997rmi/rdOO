//! rdOO — cliente RDP ultraligero para macOS.
//! Lista de equipos en iCloud Drive, contraseñas en el Llavero,
//! conexión mediante ironrdp-viewer (IronRDP).

mod actualizacion_nativa;
mod archivo;
mod config;
#[cfg(target_os = "macos")]
mod dock;
mod editor;
mod icon;
mod inicio;
mod keychain;
mod launch;
mod launcher;
mod presencia;
mod ui;
mod update;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muda::{AboutMetadata, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use notify::{RecursiveMode, Watcher};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::{TrayIcon, TrayIconBuilder};

use config::Host;
use editor::Editor;
use launcher::Launcher;
use muda::accelerator::{Accelerator, Code, Modifiers};

/// Reintentos de lectura de la lista (cada 3 s, hasta 5 min) mientras iCloud no la da.
static REINTENTANDO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn lanzar_reintentos(proxy: tao::event_loop::EventLoopProxy<UserEvent>, cfg: std::path::PathBuf) {
    use std::sync::atomic::Ordering;
    if REINTENTANDO.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..100 {
            std::thread::sleep(Duration::from_secs(3));
            if CARGADO.load(Ordering::SeqCst) {
                break;
            }
            config::ensure_exists(&cfg);
            if proxy.send_event(UserEvent::Reload).is_err() {
                break;
            }
        }
        REINTENTANDO.store(false, Ordering::SeqCst);
    });
}

/// true cuando la última lectura de la lista de conexiones fue bien.
static CARGADO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug)]
pub enum UserEvent {
    Menu(MenuEvent),
    Reload,
    Ipc(String),
    UpdateIpc(String),
    Update(update::UpdateEvent),
    OpenEditor,
}

fn version_item() -> MenuItem {
    MenuItem::new(format!("rdOO {VERSION}"), false, None)
}

fn build_menu(hosts: &[Host], error: Option<&str>) -> Menu {
    let menu = Menu::new();
    let _ = menu.append(&version_item());
    let _ = menu.append(&PredefinedMenuItem::separator());

    if let Some(err) = error {
        let _ = menu.append(&MenuItem::new(format!("⚠︎ {err}"), false, None));
        let _ = menu.append(&PredefinedMenuItem::separator());
    }

    if hosts.is_empty() {
        let _ = menu.append(&MenuItem::new("(sin conexiones)", false, None));
    }
    for (i, h) in hosts.iter().enumerate() {
        let _ = menu.append(&MenuItem::with_id(format!("connect:{i}"), &h.name, true, None));
    }

    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("launcher", "Conexiones", true, None));
    let _ = menu.append(&MenuItem::with_id("editor", "Ajustes…", true, None));
    let _ = menu.append(&MenuItem::with_id("check_updates", "Buscar actualizaciones…", true, None));

    let forget = Submenu::new("Olvidar contraseña", !hosts.is_empty());
    for (i, h) in hosts.iter().enumerate() {
        let _ = forget.append(&MenuItem::with_id(format!("forget:{i}"), &h.name, true, None));
    }
    let _ = menu.append(&forget);
    let _ = menu.append(&MenuItem::with_id("edit", "Abrir hosts.toml", true, None));
    let _ = menu.append(&MenuItem::with_id("logs", "Ver logs", true, None));
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("quit", "Salir", true, None));
    menu
}

/// Etiqueta «nombre (dominio\usuario)» para los menús.
fn host_label(h: &Host) -> String {
    let cred = if h.user.is_empty() {
        String::new()
    } else {
        match h.domain.as_deref().filter(|d| !d.is_empty()) {
            Some(d) => format!("{d}\\{}", h.user),
            None => h.user.clone(),
        }
    };
    if cred.is_empty() { h.name.clone() } else { format!("{} ({cred})", h.name) }
}

/// Menú del Dock: conexiones + ajustes.
fn build_dock_menu(hosts: &[Host]) -> Menu {
    let menu = Menu::new();
    for (i, h) in hosts.iter().enumerate() {
        let _ = menu.append(&MenuItem::with_id(format!("connect:{i}"), host_label(h), true, None));
    }
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("editor", "Ajustes…", true, None));
    menu
}

/// Barra de menú de la app (necesaria también para copiar/pegar en el editor).
fn build_app_menu() -> Menu {
    let about = PredefinedMenuItem::about(
        Some("Acerca de rdOO"),
        Some(AboutMetadata {
            name: Some("rdOO".into()),
            version: Some(VERSION.into()),
            comments: Some("Cliente RDP ligero sobre IronRDP".into()),
            ..Default::default()
        }),
    );
    let app = Submenu::new("rdOO", true);
    let _ = app.append_items(&[
        &about,
        &MenuItem::with_id("check_updates", "Buscar actualizaciones…", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id(
            "editor",
            "Ajustes…",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Comma)),
        ),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::hide(None),
        &PredefinedMenuItem::quit(Some("Salir de rdOO")),
    ]);
    let edit = Submenu::new("Edición", true);
    let _ = edit.append_items(&[
        &PredefinedMenuItem::undo(None),
        &PredefinedMenuItem::redo(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::cut(None),
        &PredefinedMenuItem::copy(None),
        &PredefinedMenuItem::paste(None),
        &PredefinedMenuItem::select_all(None),
    ]);
    let window = Submenu::new("Ventana", true);
    let _ = window.append_items(&[
        &MenuItem::with_id(
            "launcher",
            "Conexiones",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit0)),
        ),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::minimize(None),
        &PredefinedMenuItem::close_window(Some("Cerrar")),
    ]);
    let menu = Menu::new();
    let _ = menu.append_items(&[&app, &edit, &window]);
    menu
}

struct State {
    /// Archivo tal cual (para el editor)
    file: config::File,
    /// Conexiones con usuario resuelto (para menús y conexión)
    hosts: Vec<Host>,
    tray: Option<TrayIcon>,
    dock_menu: Option<Menu>,
    app_menu: Option<Menu>,
    editor: Option<Editor>,
    launcher: Option<Launcher>,
    update: update::Update,
    proxy: tao::event_loop::EventLoopProxy<UserEvent>,
}

impl State {
    fn reload(&mut self, path: &Path) {
        let (file, mut err) = match config::load(path) {
            Ok(f) => {
                CARGADO.store(true, std::sync::atomic::Ordering::SeqCst);
                config::guardar_copia_local(path);
                (f, None)
            }
            Err(e) => {
                // iCloud Drive puede tener el archivo solo en la nube («Optimizar
                // almacenamiento») y no poder bajarlo al encender o despertar el Mac.
                // Se usa la última lista buena (en memoria o la copia local) y se
                // reintenta, en vez de dejar la lista vacía.
                CARGADO.store(false, std::sync::atomic::Ordering::SeqCst);
                lanzar_reintentos(self.proxy.clone(), path.to_path_buf());
                if !self.file.hosts.is_empty() {
                    return;
                }
                match config::load_copia_local() {
                    Some(f) => (f, None),
                    None => (config::File::default(), Some(e)),
                }
            }
        };
        self.hosts = Vec::new();
        for h in &file.hosts {
            match h.resolve(&file.logins) {
                Ok(r) => self.hosts.push(r),
                Err(e) => err = err.or(Some(e)),
            }
        }
        self.file = file;
        if let Some(t) = &self.tray {
            t.set_menu(Some(Box::new(build_menu(&self.hosts, err.as_deref()))));
        }
        let dock = build_dock_menu(&self.hosts);
        #[cfg(target_os = "macos")]
        {
            use muda::ContextMenu;
            dock::set_menu(dock.ns_menu());
        }
        self.dock_menu = Some(dock);
        if let Some(l) = &self.launcher {
            l.set_hosts(&self.hosts);
        }
    }
}

fn main() {
    let cfg_path = config::config_path();
    config::ensure_exists(&cfg_path);

    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // «Mostrar en el Dock» (Ajustes › General).
        let politica = if presencia::Presencia::leer(true).dock {
            ActivationPolicy::Regular
        } else {
            ActivationPolicy::Accessory
        };
        event_loop.set_activation_policy(politica);
    }

    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    }));

    // Vigila la carpeta (iCloud reemplaza el archivo al sincronizar).
    let proxy_w = Mutex::new(event_loop.create_proxy());
    let last = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(10)));
    let watch_name = cfg_path.file_name().map(|s| s.to_owned());
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res
            && ev.paths.iter().any(|p| p.file_name().map(|s| s.to_owned()) == watch_name)
        {
            let mut l = last.lock().unwrap();
            if l.elapsed() > Duration::from_millis(500) {
                *l = Instant::now();
                let _ = proxy_w.lock().unwrap().send_event(UserEvent::Reload);
            }
        }
    })
    .ok();
    if let (Some(w), Some(dir)) = (watcher.as_mut(), cfg_path.parent()) {
        let _ = w.watch(dir, RecursiveMode::NonRecursive);
    }


    let ipc_proxy = event_loop.create_proxy();
    let proxy_reintentos = event_loop.create_proxy();
    let update = update::Update::new(ipc_proxy.clone());
    let mut st = State { file: config::File::default(), hosts: Vec::new(), tray: None, dock_menu: None, app_menu: None, editor: None, launcher: None, update, proxy: proxy_reintentos };

    event_loop.run(move |event, target, control_flow| {
        if st.update.is_downloading() {
            st.update.poll();
            *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(150));
        } else {
            *control_flow = ControlFlow::Wait;
        }
        let _keep = &watcher;

        let open_editor = |st: &mut State| match &st.editor {
            Some(e) => e.focus(),
            None => st.editor = Editor::open(target, ipc_proxy.clone(), &st.file),
        };
        let open_launcher = |st: &mut State| match &st.launcher {
            Some(l) => l.focus(),
            None => st.launcher = Launcher::open(target, ipc_proxy.clone(), &st.hosts),
        };

        match event {
            Event::NewEvents(StartCause::Init) => {
                let app_menu = build_app_menu();
                #[cfg(target_os = "macos")]
                app_menu.init_for_nsapp();
                st.app_menu = Some(app_menu);

                let t = TrayIconBuilder::new()
                    .with_icon_templated(icon::tray_icon())
                    .with_tooltip(format!("rdOO {VERSION}"))
                    .build()
                    .expect("no se pudo crear el icono de la barra de menú");
                // «Mostrar en la barra de menús» (Ajustes › General).
                let _ = t.set_visible(presencia::Presencia::leer(true).barra);
                st.tray = Some(t);
                #[cfg(target_os = "macos")]
                dock::install();
                st.reload(&cfg_path);
                if std::env::var_os("RDOO_OPEN_EDITOR").is_some() {
                    open_editor(&mut st);
                } else {
                    open_launcher(&mut st);
                }
                if st.update.auto_check() {
                    st.update.check(target);
                }
            }
            // Clic en el icono del Dock / volver a abrir la app.
            Event::Reopen { .. } => open_launcher(&mut st),
            Event::WindowEvent { window_id, event: WindowEvent::CloseRequested, .. } => {
                if st.editor.as_ref().is_some_and(|e| e.id() == window_id) {
                    st.editor = None;
                }
                if st.launcher.as_ref().is_some_and(|l| l.id() == window_id) {
                    st.launcher = None;
                }
                if st.update.window_id() == Some(window_id) {
                    st.update.window_closed();
                }
            }
            Event::UserEvent(UserEvent::Reload) => st.reload(&cfg_path),
            Event::UserEvent(UserEvent::OpenEditor) => open_editor(&mut st),
            Event::UserEvent(UserEvent::Ipc(msg)) => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&msg) else { return };
                let logins: Vec<config::Login> = serde_json::from_value(v["logins"].clone()).unwrap_or_default();
                let host = || serde_json::from_value::<Host>(v["host"].clone()).ok();
                match v["cmd"].as_str() {
                    Some("launch") => {
                        if let Some(h) = v["index"].as_u64().and_then(|i| st.hosts.get(i as usize)) {
                            launch::connect(h.clone());
                        }
                    }
                    Some("settings") => open_editor(&mut st),
                    Some("check_updates") => st.update.check(target),
                    Some("cfg_open") => ui::open_text(&cfg_path),
                    Some("cfg_reveal") => {
                        let _ = std::process::Command::new("open").arg("-R").arg(&cfg_path).spawn();
                    }
                    Some("cfg_export") => {
                        let msg = match archivo::exportar(&cfg_path) {
                            Ok(Some(p)) => format!("Exportado a {}", p.display()),
                            Ok(None) => String::new(),
                            Err(e) => format!("No se pudo exportar: {e}"),
                        };
                        if let Some(ed) = &st.editor {
                            ed.focus();
                            if !msg.is_empty() {
                                ed.notice(&msg);
                            }
                        }
                    }
                    Some("cfg_import") => {
                        if let Some(origen) = archivo::elegir_para_importar() {
                            match config::load(&origen) {
                                Err(e) => actualizacion_nativa::alerta("No se pudo importar", &e, "OK", true),
                                Ok(nuevo) => {
                                    let texto = format!(
                                        "El archivo tiene {} conexiones y {} usuarios. Sustituirán a los actuales \
                                         (se guarda una copia como hosts.toml.bak). Las contraseñas no cambian.",
                                        nuevo.hosts.len(),
                                        nuevo.logins.len()
                                    );
                                    if actualizacion_nativa::confirmar("¿Importar conexiones?", &texto, "Importar", "Cancelar") {
                                        let _ = std::fs::copy(&cfg_path, cfg_path.with_extension("toml.bak"));
                                        match config::save(&cfg_path, &nuevo) {
                                            Ok(()) => {
                                                st.reload(&cfg_path);
                                                // Reabrir Ajustes con los datos nuevos.
                                                st.editor = None;
                                                open_editor(&mut st);
                                                if let Some(ed) = &st.editor {
                                                    ed.notice("Conexiones importadas ✓");
                                                }
                                            }
                                            Err(e) => actualizacion_nativa::alerta("No se pudo importar", &e, "OK", true),
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some("save") => {
                        let res = serde_json::from_value::<Vec<Host>>(v["hosts"].clone())
                            .map_err(|e| e.to_string())
                            .and_then(|hosts| config::save(&cfg_path, &config::File { logins: logins.clone(), hosts }));
                        if res.is_ok() {
                            st.reload(&cfg_path);
                        }
                        if let Some(e) = &st.editor {
                            e.saved(res);
                        }
                    }
                    Some("connect") => {
                        if let Some(h) = host() {
                            match h.resolve(&logins) {
                                Ok(h) => launch::connect(h),
                                Err(msg) => {
                                    if let Some(e) = &st.editor {
                                        e.notice(&msg);
                                    }
                                }
                            }
                        }
                    }
                    Some("forget") => {
                        if let Some(h) = host() {
                            keychain::delete(&h.keychain_account());
                            if let Some(e) = &st.editor {
                                e.notice(&format!("Contraseña de «{}» eliminada del Llavero.", h.name));
                            }
                        }
                    }
                    Some("set_password") => {
                        if let (Some(acc), Some(pw)) =
                            (v["account"].as_str(), v["password"].as_str())
                            && !acc.is_empty()
                            && !pw.is_empty()
                        {
                            keychain::set(acc, pw);
                            if let Some(e) = &st.editor {
                                e.password_saved(acc);
                            }
                        }
                    }
                    Some("forget_login") => {
                        if let Some(name) = v["name"].as_str() {
                            keychain::delete(&format!("login:{name}"));
                            if let Some(e) = &st.editor {
                                e.notice(&format!("Contraseña del usuario «{name}» eliminada del Llavero."));
                            }
                        }
                    }
                    Some("set_presencia") => {
                        let p = presencia::Presencia {
                            dock: v["dock"].as_bool().unwrap_or(true),
                            barra: v["barra"].as_bool().unwrap_or(true),
                        }
                        .normalizada();
                        p.guardar();
                        presencia::aplicar_dock(p.dock);
                        if let Some(t) = &st.tray {
                            let _ = t.set_visible(p.barra);
                        }
                        if let Some(ed) = &st.editor {
                            ed.presencia_state();
                            ed.focus();
                        }
                    }
                    Some("set_login") => {
                        let on = v["on"].as_bool().unwrap_or(false);
                        let msg = match inicio::fijar(on) {
                            Ok(inicio::Cambio::Hecho) if on => "rdOO se abrirá al iniciar sesión.".to_string(),
                            Ok(inicio::Cambio::Hecho) => "rdOO ya no se abrirá al iniciar sesión.".to_string(),
                            Ok(inicio::Cambio::NecesitaAprobacion) => {
                                "macOS pide aprobarlo en Ajustes del Sistema › General › Elementos de inicio de sesión."
                                    .to_string()
                            }
                            Err(e) => format!("No se pudo cambiar el inicio automático: {e}"),
                        };
                        if let Some(ed) = &st.editor {
                            ed.login_state();
                            ed.notice(&msg);
                        }
                    }
                    Some("close") => st.editor = None,
                    _ => {}
                }
            }
            Event::UserEvent(UserEvent::UpdateIpc(msg)) => {
                st.update.handle_ipc(&msg, target);
            }
            Event::UserEvent(UserEvent::Update(ev)) => {
                if st.update.handle_event(ev, target) {
                    // Como fileOO: salir del proceso de forma explícita para que
                    // el instalador sustituya el .app sin una instancia viva.
                    *control_flow = ControlFlow::Exit;
                    std::process::exit(0);
                }
            }
            Event::UserEvent(UserEvent::Menu(e)) => {
                let id = e.id.as_ref();
                if let Some(i) = id.strip_prefix("connect:").and_then(|s| s.parse::<usize>().ok()) {
                    if let Some(h) = st.hosts.get(i).cloned() {
                        launch::connect(h);
                    }
                } else if let Some(i) = id.strip_prefix("forget:").and_then(|s| s.parse::<usize>().ok()) {
                    if let Some(h) = st.hosts.get(i) {
                        keychain::delete(&h.keychain_account());
                        ui::notify(&format!("Contraseña de «{}» eliminada del Llavero.", h.name));
                    }
                } else {
                    match id {
                        "editor" => open_editor(&mut st),
                        "launcher" => open_launcher(&mut st),
                        "check_updates" => st.update.check(target),
                        "edit" => ui::open_text(&cfg_path),
                        "logs" => ui::open_path(&launch::log_dir()),
                        "quit" => *control_flow = ControlFlow::Exit,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    });
}
