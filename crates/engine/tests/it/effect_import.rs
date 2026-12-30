use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use lightcraft_engine::Session;
use serde_json::json;

#[test]
fn selecting_a_nested_folder_restores_its_depth_budget() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("lc-effect-depth-{}-{stamp}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let leaf = root.join("a/b/c/d/e/f/g/h");
    let child = leaf.join("child");
    fs::create_dir_all(&child).unwrap();
    fs::write(leaf.join("warm.lceffect"), br#"{"name":"Warm"}"#).unwrap();
    fs::write(child.join("cool.lceffect"), br#"{"name":"Cool"}"#).unwrap();

    let result = Session::new().execute("mask.importEffects", &json!({"paths": [&root, &leaf], "dryRun": true}));
    fs::remove_dir_all(&root).unwrap();
    let result = result.unwrap();
    assert_eq!(result["failed"], json!([]));
    let mut names: Vec<_> = result["imported"].as_array().unwrap().iter().map(|row| row["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Cool", "Warm"]);
}
