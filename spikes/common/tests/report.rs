#[test]
fn report_json_has_every_required_field() {
    let mut s = spike_common::Samples::new();
    for v in 1..=100 {
        s.push(v as f64);
    }
    let report = spike_common::Report {
        title: "t".into(),
        env: spike_common::collect_env(),
        network_label: "loopback".into(),
        stages: vec![spike_common::StageStat::new("encode", "ms", &s)],
        notes: vec![],
    };
    let path = std::env::temp_dir().join("spike_common_report_test.json");
    spike_common::write_json(&path, &report).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["network_label"], "loopback");
    assert_eq!(v["stages"][0]["name"], "encode");
    assert_eq!(v["stages"][0]["p50"], 50.5);
    assert!(v["env"]["on_ac"].is_boolean());
    assert!(v["env"]["cpu"].is_string());
}
