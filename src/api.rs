use crate::{
    auto_shutdown,
    manager::{Job, Manager, Result},
    nat,
};
use serde_json::{Value, json};
use std::{
    io,
    net::{Ipv4Addr, ToSocketAddrs},
    sync::{Arc, Mutex},
    thread,
};

pub type State = Arc<Mutex<Manager>>;

pub fn dispatch(state: &State, method: &str, route: &str, input: Value) -> Result<Value> {
    if (method, route) == ("GET", "/api/items") {
        return Ok(json!(crate::items::catalog()));
    }
    let tokens: Vec<_> = route.trim_matches('/').split('/').collect();
    if method == "POST"
        && let ["api", "servers", id, "give-item"] = tokens.as_slice()
    {
        let gift = state
            .lock()
            .map_err(|_| io::Error::other("Reiniciá el panel."))?
            .prepare_gift(id.parse()?, &input)?;
        return gift.deliver();
    }
    if method == "POST"
        && let ["api", "servers", id, "teleport"] = tokens.as_slice()
    {
        let teleport = state
            .lock()
            .map_err(|_| io::Error::other("Reiniciá el panel."))?
            .prepare_teleport(id.parse()?, &input)?;
        return teleport.execute();
    }
    if method == "POST"
        && let ["api", "servers", id, "delete"] = tokens.as_slice()
    {
        let action = {
            let mut manager = state
                .lock()
                .map_err(|_| io::Error::other("Reiniciá el panel."))?;
            manager.prepare_delete(id.parse()?, &input)?
        };
        return action.run(state);
    }
    if method == "POST"
        && let ["api", "servers", id, "move"] = tokens.as_slice()
    {
        let (id, source, action) = {
            let mut manager = state
                .lock()
                .map_err(|_| io::Error::other("Reiniciá el panel."))?;
            let id = id.parse()?;
            let action = manager.prepare_move(id, &input)?;
            let source = manager.server(id)?.root;
            (id, source, action)
        };
        let result = action.run(state);
        if let Ok(mut manager) = state.lock() {
            manager.end_move_reservation(id, &source);
        }
        return result;
    }
    if method == "POST"
        && let ["api", "servers", id, "network-check"] = tokens.as_slice()
    {
        return network_check(state, id.parse()?, &input);
    }
    if method == "POST"
        && let ["api", "servers", id, "auto-shutdown"] = tokens.as_slice()
    {
        return auto_shutdown::schedule(state, id.parse()?, &input);
    }
    if method == "POST"
        && let ["api", "servers", id, "auto-shutdown-cancel"] = tokens.as_slice()
    {
        return auto_shutdown::cancel(state, id.parse()?);
    }
    if method == "POST"
        && let ["api", "servers", id, "rcon-check"] = tokens.as_slice()
    {
        return auto_shutdown::check_rcon_now(state, id.parse()?);
    }
    if method == "POST"
        && let ["api", "servers", id, "rcon-fix"] = tokens.as_slice()
    {
        let id: u64 = id.parse()?;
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
        let mut manager = state
            .lock()
            .map_err(|_| io::Error::other("Reiniciá el panel."))?;
        return match auto_shutdown::prepare_rcon_fix(&mut manager, id, input["confirmed"] == true)?
        {
            auto_shutdown::RconFixOutcome::Done(value) => Ok(value),
            auto_shutdown::RconFixOutcome::Restart(job) => {
                spawn_job(state, &mut manager, job);
                Ok(json!({
                    "restarting": true,
                    "message": "Ya corregimos RCON y estamos reiniciando el servidor con guardado. Cuando termine de volver y RCON responda, se habilita el apagado automático solo."
                }))
            }
        };
    }
    let mut manager = state
        .lock()
        .map_err(|_| io::Error::other("Reiniciá el panel."))?;
    match (method, route) {
        ("GET", "/api/servers") => return Ok(manager.list()),
        ("POST", "/api/create") => {
            let created = manager.create(&input)?;
            let id = created["id"].as_u64().unwrap_or_default();
            let job = manager.install_job(id)?;
            spawn_job(state, &mut manager, job);
            return Ok(json!({
                "id": id,
                "message": "Servidor creado. La preparación continúa en segundo plano."
            }));
        }
        ("POST", "/api/import") => return manager.import(&input),
        _ => {}
    }
    if let ["api", "servers", id, action] = tokens.as_slice() {
        let id = id.parse()?;
        match (method, *action) {
            ("GET", "details") => return manager.details(id),
            ("GET", "players") => return manager.players(id),
            ("POST", "players") => return manager.player_action(id, &input),
            ("GET", "log") => return manager.logs(id, false),
            ("GET", "steam-log") => return manager.logs(id, true),
            ("POST", "save") => return manager.save(id, &input),
            ("GET", "tunnel") => return manager.tunnel_status(id),
            ("POST", "tunnel") => return manager.save_tunnel_config(id, &input),
            ("POST", "open-backups") => return manager.open_backups(id),
            ("POST", "action") => {
                let job = manager.action(
                    id,
                    crate::manager::field(&input, "operation")?,
                    input["restartConfirmed"] == true,
                )?;
                spawn_job(state, &mut manager, job);
                return Ok(json!({"message":"Operación iniciada."}));
            }
            _ => {}
        }
    }
    Err(io::Error::other("Ruta desconocida.").into())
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
