//! `config_path()` honours the `PASTA_CONFIG` override. Kept in its own test
//! binary so the environment changes here cannot race other config readers.

use pasta_common::config::config_path;
use std::path::PathBuf;

#[test]
fn pasta_config_env_overrides_the_default_path() {
    let default = dirs::home_dir().unwrap().join(".pasta/config.toml");

    std::env::remove_var("PASTA_CONFIG");
    assert_eq!(config_path(), default);

    std::env::set_var("PASTA_CONFIG", "");
    assert_eq!(config_path(), default, "an empty PASTA_CONFIG is ignored");

    std::env::set_var("PASTA_CONFIG", "/scratch/pasta-test/config.toml");
    assert_eq!(
        config_path(),
        PathBuf::from("/scratch/pasta-test/config.toml")
    );
    std::env::remove_var("PASTA_CONFIG");
}
