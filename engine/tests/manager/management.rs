use super::*;
use linuxidm::BulkAction::{Pause, Remove, Resume};

#[test]
fn batch_is_atomic_and_keeps_existing_files_and_partial_data() {
    let f = Fixture::new();
    let db = f.manager();
    let entries = [
        ("https://example.org/a".to_owned(), "film.mp4".to_owned()),
        ("https://example.org/b".to_owned(), "film.mp4".to_owned()),
    ];
    assert!(db.enqueue_batch(&f.0, &entries, 4, 2, false).is_err());
    assert!(db.jobs().unwrap().is_empty());
    fs::write(f.0.join("film.mp4"), b"keep").unwrap();
    fs::write(f.0.join("film (1).mp4.part"), b"saved").unwrap();
    assert_eq!(db.enqueue_batch(&f.0, &entries, 4, 2, true).unwrap(), 2);
    let jobs = db.jobs().unwrap();
    assert_eq!(jobs[0].output, f.0.join("film (2).mp4"));
    assert_eq!(jobs[1].output, f.0.join("film (3).mp4"));
    assert_eq!(fs::read(f.0.join("film.mp4")).unwrap(), b"keep");
    assert_eq!(fs::read(f.0.join("film (1).mp4.part")).unwrap(), b"saved");
    assert!(
        db.enqueue_batch(
            &f.0,
            &[("https://example.org/x".into(), "../outside".into())],
            1,
            0,
            true
        )
        .is_err()
    );
    assert!(
        db.enqueue_batch(
            &f.0,
            &[
                ("https://example.org/x".into(), "ok".into()),
                ("file:///tmp/test".into(), "oops".into())
            ],
            1,
            0,
            true
        )
        .is_err()
    );
    assert_eq!(db.jobs().unwrap().len(), 2);
}

#[test]
fn bulk_controls_filter_states_and_never_remove_active_or_paused_jobs() {
    let f = Fixture::new();
    let db = f.manager();
    for name in ["first", "second", "third"] {
        db.enqueue(
            "https://example.org/archive?key=private",
            &f.0.join(name),
            4,
            0,
        )
        .unwrap();
    }
    db.cancel(3).unwrap();
    assert_eq!(db.manage(&[1, 2, 2, 3, 100], Pause).unwrap(), 2);
    assert_eq!(db.link(3).unwrap(), "https://example.org/archive");
    assert!(db.link(2).unwrap().contains("private"));
    db.edit(2, 1, 7).unwrap();
    assert!(db.edit(2, 0, 7).is_err());
    assert!(db.edit(3, 1, 7).is_err());
    assert_eq!(db.manage(&[2, 3], Resume).unwrap(), 1);
    assert_eq!(db.manage(&[1, 2, 3], Remove).unwrap(), 1);
    let jobs = f.manager().jobs().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].priority, 7);
    assert_eq!(jobs[0].connections, 1);
    assert_eq!(jobs[0].status, Status::Queued);
    assert_eq!(jobs[1].status, Status::Paused);
    let next = db
        .enqueue("https://example.org/file", &f.0.join("fourth"), 1, 0)
        .unwrap();
    assert!(next > 3);
}

#[test]
fn restart_resets_only_verified_partial_files() {
    let f = Fixture::new();
    seed_refresh(&f, true);
    let db = f.manager();
    let name = f.0.join("file.part");
    let meta = f.0.join("file.part.json");
    let good = fs::read(&meta).unwrap();
    fs::write(&meta, b"invalid").unwrap();
    assert!(db.restart(1).is_err());
    assert_eq!(name.metadata().unwrap().len(), 8);
    assert_eq!(db.jobs().unwrap()[0].status, Status::Paused);
    fs::write(&meta, good).unwrap();
    db.restart(1).unwrap();
    assert_eq!(name.metadata().unwrap().len(), 0);
    assert_eq!(db.jobs().unwrap()[0].status, Status::Queued);
    assert_eq!(db.jobs().unwrap()[0].elapsed_ms, Some(0));
}

#[tokio::test]
async fn refreshed_links_return_to_the_queue_and_respect_saved_bytes() {
    let f = Fixture::new();
    seed_refresh(&f, false);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/fresh?key=redacted",
        listener.local_addr().unwrap()
    );
    let server = std::thread::spawn(move || {
        reply_range(&listener, "0-0", "0-0", "a", false);
        reply_range(&listener, "0-1", "0-1", "ab", true);
    });
    let db = f.manager();
    db.refresh_queued(1, &url, |_, _| {}).await.unwrap();
    server.join().unwrap();
    assert_eq!(db.link(1).unwrap(), url);
    assert_eq!(db.jobs().unwrap()[0].status, Status::Queued);
    assert_eq!(fs::read(f.0.join("file.part")).unwrap(), b"ab");
    let id = db
        .enqueue("https://example.org/a", &f.0.join("second"), 1, 0)
        .unwrap();
    db.pause(id).unwrap();
    db.refresh_queued(id, "https://example.org/new", |_, _| {})
        .await
        .unwrap();
    assert_eq!(db.link(id).unwrap(), "https://example.org/new");
}

#[test]
fn migration_preserves_history_indexes_and_error_links() {
    use rusqlite::Connection;
    let f = Fixture::new();
    let path = f.0.join("linuxidm/downloads.sqlite3");
    let old = f.manager();
    let id = old
        .enqueue("https://example.org/a?key=secret", &f.0.join("file"), 2, 0)
        .unwrap();
    drop(old);
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch("PRAGMA foreign_keys=OFF;
        CREATE TABLE legacy AS SELECT id,url,source,output,connections,priority,status,bytes,size,created_at,finished_at,error FROM jobs;
        DROP TABLE jobs;
        ALTER TABLE legacy RENAME TO jobs;
        CREATE INDEX old_index ON jobs(priority);
        INSERT INTO errors(job_id,message) VALUES(1,'old error');").unwrap();
    let current = f.manager();
    assert_eq!(current.jobs().unwrap()[0].id, id);
    assert_eq!(current.errors(id).unwrap()[0].1, "old error");
    assert!(
        sql.prepare("SELECT * FROM jobs INDEXED BY old_index")
            .is_ok()
    );
    assert_eq!(
        sql.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
            .get::<_, u32>(
            0
        ))
        .unwrap(),
        0
    );
    current.cancel(id).unwrap();
    assert_eq!(current.link(id).unwrap(), "https://example.org/a");
    fs::write(f.0.join("file"), b"important").unwrap();
    current.manage(&[id], Remove).unwrap();
    assert_eq!(fs::read(f.0.join("file")).unwrap(), b"important");
    assert!(current.errors(id).unwrap().is_empty());
}
