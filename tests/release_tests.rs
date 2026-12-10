use docker_control::commands::release::{composer_version, composer_version_script};

#[test]
fn test_composer_version() {
    assert_eq!(composer_version("9.0.x"), "9.0.x-dev");
    assert_eq!(composer_version("9.0.1"), "9.0.1");
    assert_eq!(composer_version("9.0.x-dev"), "9.0.x-dev");
}

#[test]
fn test_composer_version_script_refreshes_an_existing_lock() {
    // The lock's content-hash covers `version`, so a bump must rewrite the hash.
    assert_eq!(
        composer_version_script("1.0.1", true),
        "composer config version '1.0.1' && composer update --lock --no-install"
    );
}

#[test]
fn test_composer_version_script_creates_a_missing_lock() {
    assert_eq!(
        composer_version_script("1.0.x", false),
        "composer config version '1.0.x-dev' && composer i -o"
    );
}
