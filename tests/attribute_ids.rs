//! `--use-attribute-for-id` with the values that tippecanoe 2.82.0 gets wrong
//! (felt/tippecanoe#421): 0, negative numbers, the largest ID and text.

use std::process::Command;

/// Runs manby on a point for each value of `special`. Returns what each one
/// is in the tile, `id <n>` or the attribute's value, and the warnings.
fn ids(name: &str, values: &[&str], flags: &[&str]) -> (Vec<String>, String) {
    let dir = std::env::temp_dir().join(format!("manby-ids-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let features: String = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            format!(
                r#"{{"type":"Feature","properties":{{"special":{v},"n":{i}}},"geometry":{{"type":"Point","coordinates":[{i},1]}}}}"#
            ) + "\n"
        })
        .collect();
    std::fs::write(dir.join("in.geojsonl"), features).unwrap();
    let manby = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_manby"))
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        assert!(out.status.success(), "{args:?}: {}", text(out.stderr));
        (text(out.stdout), text(out.stderr))
    };
    let args = ["-q", "-z0", "-o", "out.mbtiles", "--use-attribute-for-id"];
    let (_, warnings) = manby(&[&args[..], &["special", "in.geojsonl"], flags].concat());
    let (decoded, _) = manby(&["decode", "out.mbtiles", "0", "0", "0"]);
    std::fs::remove_dir_all(&dir).unwrap();

    let tile: serde_json::Value = serde_json::from_str(&decoded).unwrap();
    let mut found = vec![String::new(); values.len()];
    for f in tile["features"][0]["features"].as_array().unwrap() {
        let n = f["properties"]["n"].as_u64().unwrap() as usize;
        found[n] = match (f.get("id"), f["properties"].get("special")) {
            (Some(id), None) => format!("id {id}"),
            (None, Some(v)) => v.to_string(),
            both => panic!("{}: {both:?}", values[n]),
        };
    }
    (found, warnings)
}

const VALUES: [&str; 9] = [
    "0",
    "-1",
    "18446744073709551615",
    "27",
    r#""0""#,
    r#""-1""#,
    r#""""#,
    r#"" 5""#,
    r#""0070""#,
];

#[test]
fn numbers() {
    let (found, warnings) = ids("numbers", &VALUES, &[]);
    let numbers = ["id 0", "-1", "id 18446744073709551615", "id 27"];
    assert_eq!(found[..4], numbers);
    // text stays an attribute
    assert_eq!(found[4..], VALUES[4..]);
    assert!(warnings.contains("Can't represent negative feature ID -1"));
    assert!(warnings.contains(r#""special"="0" as feature ID is not a number"#));
    assert!(!warnings.contains("too-large"), "{warnings}");
}

#[test]
fn text_with_convert_stringified_ids_to_numbers() {
    let (found, warnings) = ids("text", &VALUES, &["-aI"]);
    let numbers = ["id 0", "-1", "id 18446744073709551615", "id 27"];
    assert_eq!(found[..4], numbers);
    assert_eq!(found[4..], ["id 0", r#""-1""#, r#""""#, r#"" 5""#, "id 70"]);
    assert!(warnings.contains("Can't represent negative feature ID -1"));
    assert!(warnings.contains(r#""special"="" as feature ID is not a number"#));
    assert!(!warnings.contains("too-large"), "{warnings}");
}

#[test]
fn too_large_or_not_whole() {
    let values = ["18446744073709551616", "2.5", r#""00""#];
    let (found, warnings) = ids("large", &values, &["-aI"]);
    assert_eq!(found[1..], ["2.5", "id 0"]);
    assert!(!found[0].starts_with("id"), "{found:?}");
    assert!(warnings.contains("too-large feature ID"));
    assert!(warnings.contains("non-integer feature ID 2.5"));
}
