use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    pub name: Option<String>,
    pub online: Option<bool>,
    pub admin: bool,
    pub banned: bool,
    pub default_admin: bool,
    pub default_ban: bool,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 17 && id.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn read_list(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

pub fn list_ids(text: &str) -> impl Iterator<Item = &str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|id| valid_id(id))
}

pub fn edit_list(text: &str, id: &str, add: bool) -> Option<String> {
    if list_ids(text).any(|existing| existing == id) == add {
        return None;
    }
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", text),
    };
    let mut result = String::from(bom);
    if add {
        let ending = if body.contains("\r\n") { "\r\n" } else { "\n" };
        result.push_str(body);
        if !body.is_empty() && !body.ends_with('\n') {
            result.push_str(ending);
        }
        result.push_str(id);
        result.push_str(ending);
    } else {
        for line in body.split_inclusive('\n').filter(|line| line.trim() != id) {
            result.push_str(line);
        }
    }
    Some(result)
}

pub fn from_log(path: &Path) -> io::Result<(BTreeMap<String, Player>, bool)> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((BTreeMap::new(), false));
        }
        Err(error) => return Err(error),
    };
    const LIMIT: u64 = 4 * 1024 * 1024;
    let start = file.metadata()?.len().saturating_sub(LIMIT);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(LIMIT).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines = if start == 0 {
        text.as_ref()
    } else {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    };
    // The final line may still be getting written by the server.
    let complete = lines.rsplit_once('\n').map_or("", |(complete, _)| complete);
    Ok((parse_log(complete), start != 0))
}

fn parse_log(log: &str) -> BTreeMap<String, Player> {
    let mut players = BTreeMap::<String, Player>::new();
    let mut connections = HashMap::<&str, &str>::new();
    for line in log.lines() {
        let Some((endpoint, event)) = line
            .strip_prefix("User '{Steam ")
            .and_then(|line| line.split_once("}'"))
        else {
            continue;
        };
        if endpoint.is_empty() || !endpoint.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if event.starts_with(" disconnected. approvedUserIndex: ") {
            if let Some(id) = connections.remove(endpoint) {
                players.entry(id.into()).or_default().online = Some(false);
            }
        } else if let Some((id, name)) = join(event) {
            let player = players.entry(id.into()).or_default();
            player.name = Some(name.into()).filter(|name: &String| !name.is_empty());
            player.online = Some(true);
            connections.insert(endpoint, id);
        }
    }
    players
}

fn join(event: &str) -> Option<(&str, &str)> {
    let (id, details) = event
        .strip_prefix(" '")?
        .split_once("', approvedUserIndex: ")?;
    let (index, character) = details.split_once(", Character: '")?;
    let (name, _) = character.rsplit_once("' connected as ID '")?;
    (valid_id(id) && index.parse::<u32>().is_ok()).then_some((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_vanilla_connections_by_steam_id() {
        let players = parse_log(concat!(
            "User '{Steam 12}' '76561198000000001', approvedUserIndex: 0, Character: 'D'Arcy' connected as ID '1,1', Entity '1,1'.\n",
            "User '{Steam 13}' '76561198000000002', approvedUserIndex: 1, Character: 'Luz' connected as ID '2,1', Entity '2,1'.\n",
            "User '{Steam 12}' disconnected. approvedUserIndex: 0 Reason: Timeout\n",
            "User '{Steam 99}' disconnected. approvedUserIndex: 3 Reason: AuthenticationError\n",
        ));
        assert_eq!(players.len(), 2);
        assert_eq!(players["76561198000000001"].name.as_deref(), Some("D'Arcy"));
        assert_eq!(players["76561198000000001"].online, Some(false));
        assert_eq!(players["76561198000000002"].online, Some(true));
    }

    #[test]
    fn edits_only_the_requested_list_entry() {
        let id = "76561198000000001";
        let original = "\u{feff}# comentario\r\n76561198000000002\r\n";
        let added = edit_list(original, id, true).unwrap();
        assert_eq!(added, format!("{original}{id}\r\n"));
        assert!(edit_list(&added, id, true).is_none());
        assert_eq!(edit_list(&added, id, false).as_deref(), Some(original));
    }
}
