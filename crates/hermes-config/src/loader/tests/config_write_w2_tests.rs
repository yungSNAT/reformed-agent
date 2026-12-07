use super::*;

#[test]
fn set_yaml_path_with_no_parts_replaces_the_value() {
    let mut root: serde_yaml::Value = serde_yaml::from_str("model: old").unwrap();
    set_yaml_path(&mut root, &[], serde_yaml::Value::String("new".to_string())).unwrap();
    assert_eq!(root, serde_yaml::Value::String("new".to_string()));
}

#[test]
fn split_config_key_drops_empty_segments_and_maps_llm() {
    assert_eq!(
        split_config_key("llm..model."),
        vec!["llm_providers".to_string(), "model".to_string()]
    );
    assert!(split_config_key("...").is_empty());
}
