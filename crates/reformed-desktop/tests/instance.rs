//! One window per Hermes home.

use reformed_desktop::instance;

#[test]
fn a_second_lock_is_refused_until_the_first_is_released() {
    let home = tempfile::tempdir().unwrap();
    let first = instance::acquire(home.path()).expect("first lock");
    assert!(home.path().join(instance::LOCK_FILE).is_file());

    let second = instance::acquire(home.path()).expect_err("second lock refused");
    assert!(second.already_open());
    assert!(
        second.to_string().contains("already open"),
        "message: {second}"
    );

    drop(first);
    instance::acquire(home.path()).expect("lock released with the first");
}

#[test]
fn a_home_that_cannot_be_created_is_an_error_naming_it() {
    let parent = tempfile::tempdir().unwrap();
    let file = parent.path().join("not-a-folder");
    std::fs::write(&file, b"").unwrap();
    let home = file.join("home");

    let err = instance::acquire(&home).expect_err("no home");
    assert!(!err.already_open());
    let message = err.to_string();
    assert!(
        message.starts_with("Couldn't take the lock "),
        "message: {message}"
    );
    assert!(message.contains("home"), "message: {message}");
}
