use crate::manager::Result;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, io, sync::LazyLock};

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Boolean,
    Integer,
    Number,
    Choice,
}

#[derive(Deserialize)]
struct Rule {
    key: String,
    title: String,
    kind: Kind,
    min: Option<f64>,
    max: Option<f64>,
    choices: Option<Vec<Choice>>,
}

#[derive(Deserialize)]
struct Choice {
    value: Value,
}

#[derive(Deserialize)]
struct Group {
    rules: Vec<Rule>,
}

static RULES: LazyLock<HashMap<String, Rule>> = LazyLock::new(|| {
    serde_json::from_str::<Vec<Group>>(include_str!("../ui/world-settings.json"))
        .expect("valid embedded world settings catalogue")
        .into_iter()
        .flat_map(|group| group.rules)
        .map(|rule| (rule.key.clone(), rule))
        .collect()
});

fn invalid(message: String) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message).into()
}

pub fn preserve_advanced(base: &mut Value, old: Value, preset: &Value) {
    fn visit(base: &mut Value, old: Value, preset: &Value, prefix: &str) {
        let (Some(base), Value::Object(old)) = (base.as_object_mut(), old) else {
            return;
        };
        for (key, value) in old {
            let path = format!("{prefix}{key}");
            let preset_value = &preset[&key];
            if let Some(current) = base.get_mut(&key).filter(|current| current.is_object()) {
                visit(current, value, preset_value, &format!("{path}."));
            } else if !RULES.contains_key(&path) && preset_value.is_null() {
                base.insert(key, value);
            }
        }
    }
    visit(base, old, preset, "");
}

pub fn apply_patch(effective: &Value, overrides: &mut Value, changes: &Value) -> Result<()> {
    let changes = changes
        .as_object()
        .filter(|changes| !changes.is_empty())
        .ok_or_else(|| invalid("Modificá al menos un ajuste antes de guardar.".into()))?;
    for (key, change) in changes {
        let rule = RULES
            .get(key)
            .ok_or_else(|| invalid(format!("Ajuste desconocido: {key}.")))?;
        let parts: Vec<_> = key.split('.').collect();
        let current = parts
            .iter()
            .try_fold(effective, |parent, part| parent.get(*part))
            .ok_or_else(|| {
                invalid(format!(
                    "{} no está disponible en esta versión del servidor.",
                    rule.title
                ))
            })?;
        let before = &change["before"];
        let same_number = before
            .as_f64()
            .zip(current.as_f64())
            .is_some_and(|(before, current)| before == current);
        if before != current && !same_number {
            return Err(invalid(format!(
                "{} cambió desde que abriste la configuración. Volvé a cargar el servidor.",
                rule.title
            )));
        }
        let value = &change["value"];
        let valid = match rule.kind {
            Kind::Boolean => value.is_boolean(),
            Kind::Integer => value.is_i64() || value.is_u64(),
            Kind::Number => value.is_number(),
            Kind::Choice => rule
                .choices
                .as_ref()
                .is_some_and(|choices| choices.iter().any(|choice| &choice.value == value)),
        } && value.as_f64().is_none_or(|number| {
            rule.min.is_none_or(|min| number >= min) && rule.max.is_none_or(|max| number <= max)
        });
        if !valid {
            return Err(invalid(format!(
                "El valor de {} está fuera de las opciones permitidas.",
                rule.title
            )));
        }
        let mut target = &mut *overrides;
        for part in &parts[..parts.len() - 1] {
            if !target[*part].is_object() {
                target[*part] = Value::Object(Default::default());
            }
            target = &mut target[*part];
        }
        target[*parts.last().unwrap()] = value.clone();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_other_overrides_and_rejects_invalid_or_stale_settings() {
        let effective = json!({"GameTimeModifiers":{"DayStartHour":9,"DayEndHour":17}});
        let mut overrides = json!({"GameTimeModifiers":{"DayEndHour":17},"Unknown":[1,2]});
        let changes = json!({"GameTimeModifiers.DayStartHour":{"before":9,"value":7}});
        apply_patch(&effective, &mut overrides, &changes).unwrap();
        assert_eq!(
            overrides,
            json!({"GameTimeModifiers":{"DayStartHour":7,"DayEndHour":17},"Unknown":[1,2]})
        );
        let stale = json!({"GameTimeModifiers.DayStartHour":{"before":8,"value":7}});
        assert!(apply_patch(&effective, &mut overrides, &stale).is_err());
        let invalid = json!({"GameTimeModifiers.DayStartHour":{"before":9,"value":24}});
        assert!(apply_patch(&effective, &mut overrides, &invalid).is_err());
    }
}
