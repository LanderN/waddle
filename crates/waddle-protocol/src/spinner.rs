//! The verb the working indicator shows while claude works on nothing more specific, like Claude
//! Code's spinner.

use serde_json::Value;

/// Waddle's own spinner verbs.
pub const VERBS: &[&str] = &[
    "Waddling", "Huddling", "Tobogganing", "Porpoising", "Preening", "Molting", "Nesting",
    "Pebbling", "Diving", "Fishing", "Krilling", "Belly-sliding", "Flippering", "Paddling",
    "Shuffling", "Squawking", "Brooding", "Hatching", "Fluffing", "Rookering", "Ice-skating",
    "Floe-hopping", "Iceberging", "Snow-plodding", "Wing-flapping", "Beak-tapping",
    "Plunging", "Bobbing", "Splashing", "Tuxedoing", "Marching", "Wobbling",
];

/// One verb for the turn `seed` names: from `VERBS` with claude's `spinnerVerbs` setting
/// (`{"mode": "append" | "replace", "verbs": [...]}`) applied as Claude Code applies it; a
/// `replace` with no verbs keeps the defaults.
pub fn verb(setting: &Value, seed: i64) -> String {
    let own: Vec<&str> = setting["verbs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let verbs: Vec<&str> = match setting["mode"].as_str() {
        Some("replace") if !own.is_empty() => own,
        _ => VERBS.iter().copied().chain(own).collect(),
    };
    // Fibonacci hashing: consecutive seeds land far apart in the list.
    let spread = (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
    verbs[(spread % verbs.len() as u64) as usize].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_one_verb_per_turn_from_the_setting_applied_to_the_defaults() {
        assert!(VERBS.contains(&verb(&Value::Null, 7).as_str()));
        assert_eq!(verb(&Value::Null, 7), verb(&Value::Null, 7));
        let replace = |verbs: Value| json!({"mode": "replace", "verbs": verbs});
        assert_eq!(verb(&replace(json!(["Pondering"])), 7), "Pondering");
        assert!(VERBS.contains(&verb(&replace(json!([])), 7).as_str()));
        let append = json!({"mode": "append", "verbs": ["Pondering"]});
        assert!((0..2000).any(|seed| verb(&append, seed) == "Pondering"));
        assert!((0..2000).any(|seed| verb(&append, seed) == "Huddling"));
    }
}
