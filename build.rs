use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=curves.json");
    let selected: Vec<u32> = [36, 52, 64, 80, 96]
        .into_iter()
        .filter(|bits| env::var_os(format!("CARGO_FEATURE_CURVE{bits}")).is_some())
        .collect();
    assert_eq!(
        selected.len(),
        1,
        "Select exactly one curve feature (use --no-default-features)"
    );
    let bits = selected[0];
    let id = format!("ecdlp-{bits}");
    let curves: serde_json::Value =
        serde_json::from_str(&fs::read_to_string("curves.json").unwrap()).unwrap();
    let c = &curves[&id];
    let mut source = format!("pub const ID: &str = {id:?};\npub const BITS: u32 = {bits};\n");
    for (name, key) in [("P", "p"), ("N", "n"), ("CURVE_B", "b")] {
        let value = u128::from_str_radix(c[key].as_str().unwrap(), 16).unwrap();
        source.push_str(&format!("pub const {name}: u128 = {value};\n"));
    }
    let gx = u128::from_str_radix(c["gx"].as_str().unwrap(), 16).unwrap();
    let gy = u128::from_str_radix(c["gy"].as_str().unwrap(), 16).unwrap();
    source.push_str(&format!(
        "pub const G: Point = Point {{ x: {gx}, y: {gy}, infinity: false }};\n"
    ));
    for (name, key, typ) in [
        ("GROUP", "group", "u64"),
        ("WALKERS", "walkers", "usize"),
        ("DP_BITS", "dp_bits", "u32"),
    ] {
        source.push_str(&format!(
            "pub const {name}: {typ} = {};\n",
            c[key].as_u64().unwrap()
        ));
    }
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("params.rs"),
        source,
    )
    .unwrap();
}
