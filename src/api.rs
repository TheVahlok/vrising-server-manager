use crate::manager::{Manager, Result};
use serde_json::{Value, json};
use std::{
    io,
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
    let mut manager = state
        .lock()
        .map_err(|_| io::Error::other("Reiniciá el panel."))?;
    match (method, route) {
        ("GET", "/api/servers") => return Ok(manager.list()),
        ("POST", "/api/create") => return manager.create(&input),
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
            ("POST", "open-backups") => return manager.open_backups(id),
            ("POST", "action") => {
                let job = manager.action(
                    id,
                    crate::manager::field(&input, "operation")?,
                    input["restartConfirmed"] == true,
                )?;
                manager.jobs.insert(id, job.label().into());
                manager.messages.remove(&id);
                let shared = Arc::clone(state);
                thread::spawn(move || {
                    let result = job.run().unwrap_or_else(|error| format!("Error: {error}"));
                    if let Ok(mut manager) = shared.lock() {
                        if !result.is_empty() {
                            manager.messages.insert(id, result);
                        }
                        manager.jobs.remove(&id);
                    }
                });
                return Ok(json!({"message":"Operación iniciada."}));
            }
            _ => {}
        }
    }
    Err(io::Error::other("Ruta desconocida.").into())
}
