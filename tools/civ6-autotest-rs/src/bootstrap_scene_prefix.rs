//! Offline input preparation for a bootstrap scene.

use serde_json::Value;

use crate::{scenario::validate_scenario, Error, Result};

/// Extract and validate the leading setup actions used by the bootstrap authoring tool.
pub fn prepare_prefix(scene: &Value) -> Result<Value> {
    let steps = scene["steps"]
        .as_array()
        .ok_or_else(|| Error::scenario("Bootstrap prefix needs a steps array"))?;
    let prefix: Vec<_> = steps
        .iter()
        .take_while(|step| {
            matches!(
                step["action"].as_str(),
                Some("enable_mods" | "restart_game" | "configure")
            )
        })
        .cloned()
        .collect();
    if !prefix.iter().any(|step| step["action"] == "restart_game") {
        return Err(Error::scenario(
            "Bootstrap prefix needs an explicit fresh restart",
        ));
    }

    let mut prepared = scene.clone();
    prepared["steps"] = Value::Array(prefix);
    validate_scenario(&prepared)?;
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input() -> Value {
        json!({
            "name": "bootstrap input fixture",
            "judge_profile": "generic",
            "label": "unchanged metadata",
            "steps": [
                {"action": "enable_mods", "ids": ["11111111-1111-4111-8111-111111111111"]},
                {"action": "restart_game", "timeout": 30},
                {
                    "action": "configure",
                    "ruleset": "RULESET_FIXTURE",
                    "map_size": "MAPSIZE_FIXTURE",
                    "speed": "GAMESPEED_FIXTURE",
                    "seed": 7,
                    "players": [
                        {"human": true, "leader": "LEADER_FIRST", "civ": "CIVILIZATION_FIRST"},
                        {"human": false, "leader": "LEADER_SECOND", "civ": "CIVILIZATION_SECOND"}
                    ]
                },
                {"action": "load", "name": "fixture-save"},
                {"action": "restart_game", "timeout": 60}
            ]
        })
    }

    #[test]
    fn preserves_setup_actions_and_metadata_before_the_world_step() {
        let input = input();
        let original = input.clone();
        let mut expected = input.clone();
        expected["steps"].as_array_mut().unwrap().truncate(3);
        let prepared = prepare_prefix(&input).unwrap();
        assert_eq!(prepared, expected);
        assert_eq!(input, original);
    }

    #[test]
    fn rejects_a_restart_after_the_setup_prefix() {
        let mut input = input();
        input["steps"].as_array_mut().unwrap().remove(1);
        let error = prepare_prefix(&input).unwrap_err();
        assert!(
            error.to_string().contains("explicit fresh restart"),
            "{error}"
        );
    }

    #[test]
    fn rejects_missing_and_malformed_steps() {
        for malformed in [
            json!({"name":"fixture"}),
            json!({"name":"fixture","steps":false}),
        ] {
            let error = prepare_prefix(&malformed).unwrap_err();
            assert!(error.to_string().contains("steps array"), "{error}");
        }
    }

    #[test]
    fn uses_the_existing_offline_scenario_validation() {
        let mut input = input();
        input["steps"][2]["seed"] = json!("invalid");
        let error = prepare_prefix(&input).unwrap_err();
        assert!(
            error.to_string().contains("signed 32-bit integer"),
            "{error}"
        );
    }
}
