use super::common::Orb;
use serde_json::{Value, json};
use std::fs;

pub fn config(orb: &Orb) -> Value {
    serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap()
}

pub fn save(orb: &Orb, value: Value) {
    fs::write(&orb.config, value.to_string()).unwrap();
}

pub fn orb(name: &str, ancestors: &[&str]) -> Orb {
    let orb = Orb::new();
    let mut cfg = config(&orb);
    cfg["thread"] = json!(format!("{name}/main"));
    cfg["peer"] = Value::Null;
    if !ancestors.is_empty() {
        cfg["parent"] = json!({"path":ancestors, "token":format!("operator-link-for-{name}")});
    }
    cfg["provider"] = json!("codex");
    cfg["worker"] = json!([
        "python3",
        "-B",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex_stdio.py")
    ]);
    save(&orb, cfg);
    orb
}

pub fn link(parent: &Orb, child: &Orb) {
    let target = config(child);
    let name = target["thread"]
        .as_str()
        .unwrap()
        .split_once('/')
        .unwrap()
        .0;
    let mut cfg = config(parent);
    cfg["children"] =
        json!([{"host":name, "address":target["listen"], "token":target["parent"]["token"]}]);
    save(parent, cfg);
}

pub fn chain() -> (Orb, Orb, Orb) {
    let mut laptop = orb("laptop", &[]);
    let mut build = orb("buildbox", &["laptop"]);
    let mut dev = orb("devbox", &["laptop", "buildbox"]);
    link(&laptop, &build);
    link(&build, &dev);
    dev.start();
    build.start();
    laptop.start();
    (laptop, build, dev)
}
