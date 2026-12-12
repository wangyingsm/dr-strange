//! `init_named_dir_only` with no `DRSG_LOG_DIR`: stderr only, and nothing
//! written into the working directory. Its own binary, as the subscriber and
//! the working directory are process-global.

#[test]
fn no_named_dir_writes_no_file_where_it_runs() {
    let dir = std::env::temp_dir().join(format!("drsg-log-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: the only test in this binary, before any other thread starts.
    unsafe {
        std::env::remove_var("DRSG_LOG_DIR");
    }
    std::env::set_current_dir(&dir).unwrap();

    let guard = dr_strange_log::init_named_dir_only("drsg-test");
    tracing::info!("to stderr only");
    drop(guard);

    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert!(
        left.is_empty(),
        "wrote into the working directory: {left:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
