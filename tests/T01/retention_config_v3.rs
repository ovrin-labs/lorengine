use lorengine::config::{Config, MIN_RETAIN_GENERATIONS};

#[test]
fn legacy_requested_retention_stays_readable_with_explicit_effective_floor() {
    assert_eq!(MIN_RETAIN_GENERATIONS, 3);
    let defaults = Config::default();
    assert_eq!(defaults.maintenance.retain_generations, 8);
    assert_eq!(defaults.maintenance.effective_retain_generations(), 8);
    assert!(defaults.maintenance.retention_warning().is_none());
    for requested in [0usize, 1, 2, 3, 8, 16] {
        let raw = format!("[maintenance]\nretain_generations={requested}\n");
        let config = Config::from_toml(&raw).unwrap();
        assert_eq!(config.maintenance.retain_generations, requested);
        assert_eq!(
            config.maintenance.effective_retain_generations(),
            requested.max(3)
        );
        assert_eq!(
            config.maintenance.retention_warning().is_some(),
            requested < 3
        );
        let serialized = toml::to_string(&config).unwrap();
        let roundtrip = Config::from_toml(&serialized).unwrap();
        assert_eq!(roundtrip.maintenance.retain_generations, requested);
        assert_eq!(
            roundtrip.maintenance.effective_retain_generations(),
            requested.max(3)
        );
    }
}
