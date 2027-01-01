use crate::{
    auto_shutdown,
    manager::{self, Job, Manager, Result},
    nat,
};
use serde_json::{Value, json};
use std::{
    io,
    net::{Ipv4Addr, ToSocketAddrs},
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

pub type State = Arc<Mutex<Manager>>;

fn server_id(id: &str) -> Result<u64> {
    id.parse()
        .map_err(|_| manager::invalid("El identificador del servidor no es válido."))
}

fn lock(state: &State) -> Result<MutexGuard<'_, Manager>> {
    state
        .lock()
        .map_err(|_| manager::ManagerError::Failure("Reiniciá el panel.".into()))
}

/// Ruta API ya parseada: `dispatch` compara variantes en lugar de strings.
enum Route {
    Items,
    Servers,
    Create,
    Import,
    Server { id: u64, action: ServerAction },
}

enum ServerAction {
    Details,
    Players { write: bool },
    Log { steam: bool },
    Save,
    Tunnel { write: bool },
    OpenBackups,
    Operation,
    GiveItem,
    Teleport,
    Delete,
    Move,
    NetworkCheck,
    AutoShutdown,
    AutoShutdownCancel,
    RconCheck,
    RconFix,
}

fn parse_route(method: &str, path: &str) -> Result<Route> {
    let tokens: Vec<_> = path.split('/').filter(|token| !token.is_empty()).collect();
    let server = |action: ServerAction| -> Result<Route> {
        match tokens.as_slice() {
            ["servers", id, _] => Ok(Route::Server {
                id: server_id(id)?,
                action,
            }),
            _ => Err(manager::invalid("Ruta desconocida.")),
        }
    };
    Ok(match (method, tokens.as_slice()) {
        ("GET", ["items"]) => Route::Items,
        ("GET", ["servers"]) => Route::Servers,
        ("POST", ["create"]) => Route::Create,
        ("POST", ["import"]) => Route::Import,
        ("GET", ["servers", _, "details"]) => server(ServerAction::Details)?,
        (_, ["servers", _, "players"]) => server(ServerAction::Players {
            write: method == "POST",
        })?,
        ("GET", ["servers", _, "log"]) => server(ServerAction::Log { steam: false })?,
        ("GET", ["servers", _, "steam-log"]) => server(ServerAction::Log { steam: true })?,
        ("POST", ["servers", _, "save"]) => server(ServerAction::Save)?,
        (_, ["servers", _, "tunnel"]) => server(ServerAction::Tunnel {
            write: method == "POST",
        })?,
        ("POST", ["servers", _, "open-backups"]) => server(ServerAction::OpenBackups)?,
        ("POST", ["servers", _, "action"]) => server(ServerAction::Operation)?,
        ("POST", ["servers", _, "give-item"]) => server(ServerAction::GiveItem)?,
        ("POST", ["servers", _, "teleport"]) => server(ServerAction::Teleport)?,
        ("POST", ["servers", _, "delete"]) => server(ServerAction::Delete)?,
        ("POST", ["servers", _, "move"]) => server(ServerAction::Move)?,
        ("POST", ["servers", _, "network-check"]) => server(ServerAction::NetworkCheck)?,
        ("POST", ["servers", _, "auto-shutdown"]) => server(ServerAction::AutoShutdown)?,
        ("POST", ["servers", _, "auto-shutdown-cancel"]) => {
            server(ServerAction::AutoShutdownCancel)?
        }
        ("POST", ["servers", _, "rcon-check"]) => server(ServerAction::RconCheck)?,
        ("POST", ["servers", _, "rcon-fix"]) => server(ServerAction::RconFix)?,
        _ => return Err(manager::invalid("Ruta desconocida.")),
    })
}

pub fn dispatch(state: &State, method: &str, path: &str, input: Value) -> Result<Value> {
    match parse_route(method, path)? {
        Route::Items => Ok(json!(crate::items::catalog())),
        Route::Servers => Ok(lock(state)?.list()),
        Route::Create => {
            let mut manager = lock(state)?;
            let created = manager.create(&input)?;
            let id = created["id"].as_u64().unwrap_or_default();
            let job = manager.install_job(id)?;
            spawn_job(state, &mut manager, job);
            Ok(json!({
                "id": id,
                "message": "Servidor creado. La preparación continúa en segundo plano."
            }))
        }
        Route::Import => lock(state)?.import(&input),
        Route::Server { id, action } => server_dispatch(state, id, action, input),
    }
}

fn server_dispatch(state: &State, id: u64, action: ServerAction, input: Value) -> Result<Value> {
    match action {
        ServerAction::GiveItem => {
            let gift = lock(state)?.prepare_gift(id, &input)?;
            gift.deliver()
        }
        ServerAction::Teleport => {
            let teleport = lock(state)?.prepare_teleport(id, &input)?;
            teleport.execute()
        }
        ServerAction::Delete => {
            let action = lock(state)?.prepare_delete(id, &input)?;
            action.run(state)
        }
        ServerAction::Move => {
            let (source, action) = {
                let mut manager = lock(state)?;
                let action = manager.prepare_move(id, &input)?;
                let source = manager.server(id)?.root;
                (source, action)
            };
            let result = action.run(state);
            if let Ok(mut manager) = state.lock() {
                manager.end_move_reservation(id, &source);
            }
            result
        }
        ServerAction::NetworkCheck => network_check(state, id, &input),
        ServerAction::AutoShutdown => auto_shutdown::schedule(state, id, &input),
        ServerAction::AutoShutdownCancel => auto_shutdown::cancel(state, id),
        ServerAction::RconCheck => auto_shutdown::check_rcon_now(state, id),
        ServerAction::RconFix => rcon_fix(state, id, input),
        action => {
            let mut manager = lock(state)?;
            match action {
                ServerAction::Details => manager.details(id),
                ServerAction::Players { write: false } => manager.players(id),
                ServerAction::Players { write: true } => manager.player_action(id, &input),
                ServerAction::Log { steam } => manager.logs(id, steam),
                ServerAction::Save => manager.save(id, &input),
                ServerAction::Tunnel { write: false } => manager.tunnel_status(id),
                ServerAction::Tunnel { write: true } => manager.save_tunnel_config(id, &input),
                ServerAction::OpenBackups => manager.open_backups(id),
                ServerAction::Operation => {
                    let job = manager.action(
                        id,
                        manager::field(&input, "operation")?,
                        input["restartConfirmed"] == true,
                    )?;
                    spawn_job(state, &mut manager, job);
                    Ok(json!({"message":"Operación iniciada."}))
                }
                _ => unreachable!("server_dispatch covers every ServerAction"),
            }
        }
    }
}

fn rcon_fix(state: &State, id: u64, input: Value) -> Result<Value> {
    if input["confirmed"] != true {
        // First re-check live: if RCON already recovered (e.g. startup finished), never restart.
        let live = auto_shutdown::check_rcon_now(state, id)?;
        if live["state"] == "ok" {
            return Ok(json!({
                "alreadyOk": true,
                "message": "RCON ya está respondiendo correctamente. No hizo falta reiniciar."
            }));
        }
    }
    let mut manager = lock(state)?;
    match auto_shutdown::prepare_rcon_fix(&mut manager, id, input["confirmed"] == true)? {
        auto_shutdown::RconFixOutcome::Done(value) => Ok(value),
        auto_shutdown::RconFixOutcome::Restart(job) => {
            spawn_job(state, &mut manager, job);
            Ok(json!({
                "restarting": true,
                "message": "Ya corregimos RCON y estamos reiniciando el servidor con guardado. Cuando termine de volver y RCON responda, se habilita el apagado automático solo."
            }))
        }
    }
}

fn network_check(state: &State, id: u64, input: &Value) -> Result<Value> {
    // Validate manual WAN before doing any network call.
    let wan = nat::parse_manual_wan(input["wanIp"].as_str())?;
    let context = {
        let manager = state
            .lock()
            .map_err(|_| io::Error::other("Reiniciá el panel."))?;
        manager.network_context(id)?
    }; // Manager lock dropped before STUN and DNS.

    let game_port = context["gamePort"].as_u64().unwrap_or(0) as u16;
    let query_port = context["queryPort"].as_u64().unwrap_or(0) as u16;
    let running = context["running"] == true;
    let (observed_ip, stun_json, stun_error) = match nat::observe_public_ipv4() {
        Ok(obs) => {
            let ip = obs.ip;
            (Some(ip), serde_json::to_value(&obs)?, Value::Null)
        }
        Err(error) => (None, Value::Null, json!(error.to_string())),
    };
    let assessment = nat::classify_nat(observed_ip, wan);

    let endpoint_value = context["tunnel"]["endpoint"].as_str().map(str::to_owned);
    let endpoint_source = context["tunnel"]["endpointSource"]
        .as_str()
        .unwrap_or("not_detected");
    // DNS resolution only here (outside Manager lock, on user-requested network check).
    let (resolved_ips, dns_note): (Value, Value) = match &endpoint_value {
        Some(endpoint) if endpoint_source == "client_log" => match resolve_endpoint_ips(endpoint) {
            Ok(ips) => (
                json!(ips),
                json!("Resueltas bajo pedido en el chequeo de red."),
            ),
            Err(_) => (
                json!([]),
                json!("No se pudieron resolver las IPs del host en este momento."),
            ),
        },
        _ => (json!([]), Value::Null),
    };

    // Paste-ready PowerShell syntax with explicit placeholders (public query port may differ from local).
    let a2s_command =
        "& '.\\VRising Server Manager.exe' --a2s-check 'IP_O_DOMINIO_PUBLICO' PUERTO_PUBLICO_CONSULTA"
            .to_owned();
    let wan_ip_text = wan.map(|ip| ip.to_string());

    Ok(json!({
        "stun": {
            "queriedOnDemand": true,
            "ok": stun_json.is_object(),
            "observation": stun_json,
            "error": stun_error,
            "note": "Consulta STUN de sólo lectura hecha únicamente porque pediste este diagnóstico. El puerto mapeado corresponde al socket efímero de STUN, NO al puerto de juego ni de consulta."
        },
        "nat": {
            "code": assessment.code,
            "message": assessment.message,
            "wanSource": if wan.is_some() { "manual" } else { "none" },
            "wanIp": wan_ip_text,
            "wanNote": "La comparación con la WAN del router es manual (usamos la IPv4 que ingresaste, o queda indeterminada sin ella). No se consultó ni modificó la configuración del router ni del firewall."
        },
        "local": {
            "running": running,
            "game": nat::local_port_report(game_port, "game", running),
            "query": nat::local_port_report(query_port, "query", running),
            "note": "Verificaciones locales separadas por puerto. Un bind local, STUN o una prueba desde la misma LAN nunca prueban accesibilidad desde Internet."
        },
        "endpoint": {
            "value": endpoint_value,
            "source": endpoint_source,
            "note": context["tunnel"]["endpointNote"],
            "resolvedIps": resolved_ips,
            "dnsNote": dns_note
        },
        "internet": {
            "status": "not_verified_from_internet",
            "label": "no verificado desde Internet",
            "observer": "none",
            "message": "Sin observador externo integrado: el acceso desde Internet está «no verificado desde Internet» para ambos puertos.",
            "game": {
                "port": game_port,
                "status": "not_verified_from_internet",
                "message": format!("Puerto de juego UDP {game_port}: no verificado desde Internet. Para verificarlo de forma reproducible conectá el cliente de V Rising a la dirección pública desde otra red. La prueba A2S_INFO NO verifica este puerto.")
            },
            "query": {
                "port": query_port,
                "status": "not_verified_from_internet",
                "message": format!("Puerto de consulta UDP {query_port}: no verificado desde Internet. La sonda A2S_INFO verifica SÓLO este puerto de consulta, nunca el de juego."),
                "a2sCommand": a2s_command,
                "reproducibleNote": "En otra PC fuera de tu red, sin instalar nada: copiá el archivo VRising Server Manager.exe, abrí PowerShell en la carpeta donde lo pusiste y pegá el comando reemplazando 'IP_O_DOMINIO_PUBLICO' por tu IP o dominio público y PUERTO_PUBLICO_CONSULTA por el puerto público de consulta (puede diferir del puerto local de consulta). Devuelve salida JSON con scope=query. También podés usar cualquier herramienta A2S_INFO (Steam Query) existente desde Internet."
            }
        }
    }))
}

fn resolve_endpoint_ips(endpoint: &str) -> std::result::Result<Vec<String>, ()> {
    let (host, port_text) = if let Some(rest) = endpoint.strip_prefix('[') {
        let (v6, tail) = rest.split_once(']').ok_or(())?;
        (v6.to_owned(), tail.trim_start_matches(':'))
    } else {
        endpoint
            .rsplit_once(':')
            .map(|(h, p)| (h.to_owned(), p))
            .ok_or(())?
    };
    let port = port_text.parse::<u16>().map_err(|_| ())?;
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(vec![ip.to_string()]);
    }
    let addrs = (host.as_str(), port).to_socket_addrs().map_err(|_| ())?;
    let mut seen = Vec::new();
    for addr in addrs {
        let text = addr.ip().to_string();
        if !seen.contains(&text) && seen.len() < 8 {
            seen.push(text);
        }
    }
    Ok(seen)
}

fn spawn_job(state: &State, manager: &mut Manager, job: Job) {
    let id = job.id();
    manager.begin_job(&job);
    let shared = Arc::clone(state);
    let spawned = thread::Builder::new().spawn(move || {
        let progress = {
            let shared = Arc::clone(&shared);
            move |phase: &str| {
                if let Ok(mut manager) = shared.lock() {
                    manager.update_job_phase(id, phase);
                }
            }
        };
        let result = job.run(&progress);
        if let Ok(mut manager) = shared.lock() {
            manager.finish_job(id, result);
        }
    });
    if let Err(error) = spawned {
        manager.fail_job_spawn(id, &error);
    }
}
