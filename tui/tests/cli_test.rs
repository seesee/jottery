//! CLI End-to-End Tests for Jottery TUI
//!
//! These tests verify the CLI commands work correctly by running the actual binary.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

/// Get the path to the jottery binary, wherever the build put it
fn get_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_jottery"))
}

/// Create a test environment with temporary database
fn create_test_env() -> (TempDir, PathBuf) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let db_path = temp_dir.path().join("test.db");
    (temp_dir, db_path)
}

#[test]
fn test_version_flag() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .arg("--version")
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("jottery"), "Version output should contain 'jottery'");
    assert!(output.status.success(), "Version command should succeed");
}

#[test]
fn test_help_flag() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .arg("--help")
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Usage"), "Help output should contain usage info");
    assert!(stdout.contains("note"), "Help should list note command");
    assert!(stdout.contains("list"), "Help should list list command");
    assert!(stdout.contains("search"), "Help should list search command");
    assert!(stdout.contains("sync"), "Help should list sync command");
    assert!(output.status.success(), "Help command should succeed");
}

#[test]
fn test_list_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["list", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("password"), "List help should mention password option");
    assert!(stdout.contains("tag"), "List help should mention tag filter");
    assert!(output.status.success());
}

#[test]
fn test_search_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["search", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("query"), "Search help should mention query");
    assert!(stdout.contains("password"), "Search help should mention password");
    assert!(output.status.success());
}

#[test]
fn test_export_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["export", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("output"), "Export help should mention output file");
    assert!(stdout.contains("password"), "Export help should mention password");
    assert!(output.status.success());
}

#[test]
fn test_register_user_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["register-user", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("server"), "Register user help should mention server");
    assert!(stdout.contains("email"), "Register user help should mention email");
    assert!(output.status.success());
}

#[test]
fn test_register_device_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["register-device", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("server"), "Register device help should mention server");
    assert!(stdout.contains("email"), "Register device help should mention email");
    assert!(stdout.contains("device-name"), "Register device help should mention device name");
    assert!(output.status.success());
}

#[test]
fn test_database_flag() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let (_temp_dir, db_path) = create_test_env();

    // Just test that the flag is recognized (we won't actually create a database without password)
    let output = Command::new(&binary)
        .args(["--database", db_path.to_str().unwrap(), "--help"])
        .output()
        .expect("Failed to execute command");

    assert!(output.status.success(), "Database flag should be recognized");
}

#[test]
fn test_invalid_subcommand() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .arg("invalid-command-that-does-not-exist")
        .output()
        .expect("Failed to execute command");

    assert!(!output.status.success(), "Invalid subcommand should fail");
}

#[test]
fn test_export_without_required_args() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .arg("export")
        .output()
        .expect("Failed to execute command");

    // Export requires --output and --password
    assert!(!output.status.success(), "Export without args should fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("required") || stderr.contains("error"),
        "Should report missing required arguments"
    );
}

#[test]
fn test_sync_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["sync", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("password"), "Sync help should mention password");
    assert!(output.status.success());
}

#[test]
fn test_show_subcommand_help() {
    let binary = get_binary_path();
    if !binary.exists() {
        eprintln!("Binary not found at {:?}, skipping CLI test", binary);
        return;
    }

    let output = Command::new(&binary)
        .args(["show", "--help"])
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("id"), "Show help should mention note ID");
    assert!(stdout.contains("password"), "Show help should mention password");
    assert!(output.status.success());
}

/// Run jottery against one database, feeding it `input`. Returns its exit status,
/// stdout and stderr.
fn run_with_input(db: &Path, args: &[&str], input: &str) -> (bool, String, String) {
    let mut child = Command::new(get_binary_path())
        .env("JOTTERY_DB_PATH", db)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("jottery should start");

    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();

    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn run_on(db: &Path, args: &[&str]) -> (bool, String, String) {
    run_with_input(db, args, "")
}

/// A vault holding one note. Returns the note's short id.
fn vault_with_note(db: &Path, password: &str, content: &str) -> String {
    let (ok, stdout, stderr) = run_with_input(db, &["note", "-p", password], content);
    assert!(ok, "{stderr}");
    stdout.split_whitespace().last().unwrap().to_string()
}

#[test]
fn register_device_refuses_one_password_for_both_jobs() {
    let (dir, _) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();

    // Nothing listens on this port: the refusal has to come before any request
    let (ok, _, stderr) = run_on(&dir.path().join("test.db"), &[
        "register-device", "-s", "http://127.0.0.1:1", "-e", "someone@example.com",
        "-p", &password, "-k", &password,
    ]);

    assert!(!ok);
    assert!(stderr.contains("different"), "{stderr}");
}

/// Refusing here would stop someone whose passwords already match adding a device.
/// Nothing listens on this port, so the command gets as far as trying to connect.
#[test]
fn connecting_an_existing_vault_with_one_password_for_both_jobs_only_warns() {
    let (_temp_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Already here");

    let (succeeded, _, stderr) = run_on(&db, &[
        "register-device",
        "--server", "http://127.0.0.1:1",
        "--email", "someone@example.com",
        "--password", &password,
        "--key-password", &password,
    ]);

    assert!(!succeeded);
    assert!(stderr.contains("same as your notes password"), "should warn: {stderr}");
    assert!(!stderr.contains("Use different passwords"), "should not refuse: {stderr}");
}

/// Nothing listens on these, so the refusal has to come before any request is tried.
#[test]
fn a_password_does_not_go_over_plain_http_to_a_public_host_without_the_flag() {
    let (_temp_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();

    let (ok, _, stderr) = run_on(&db, &[
        "register-user", "-s", "http://notes.invalid", "-e", "someone@example.com", "-p", &password,
    ]);
    assert!(!ok);
    assert!(stderr.contains("--allow-insecure-http"), "{stderr}");

    let (ok, _, stderr) = run_on(&db, &[
        "--allow-insecure-http", "register-user", "-s", "http://notes.invalid",
        "-e", "someone@example.com", "-p", &password,
    ]);
    assert!(!ok);
    assert!(!stderr.contains("--allow-insecure-http"), "should get as far as the network: {stderr}");
}

#[test]
fn a_wrong_password_is_refused_rather_than_showing_an_empty_vault() {
    let (dir, _) = create_test_env();
    let db = dir.path().join("test.db");
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Secret");

    let wrong = uuid::Uuid::new_v4().to_string();
    let (ok, stdout, _) = run_on(&db, &["list", "-p", &wrong]);

    assert!(!ok);
    assert!(!stdout.contains("Secret"));
}

#[test]
fn a_new_vault_needs_a_password_of_eight_characters() {
    let (dir, _) = create_test_env();

    let (ok, _, stderr) = run_with_input(&dir.path().join("test.db"), &["note", "-p", "short"], "A note");

    assert!(!ok);
    assert!(stderr.contains('8'), "{stderr}");
}

#[test]
fn the_search_command_speaks_the_query_language() {
    let (_temp_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "The quick brown fox");
    vault_with_note(&db, &password, "brown quick fox");

    let (ok, stdout, stderr) = run_on(&db, &["search", "\"quick brown\"", "-p", &password]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("The quick brown fox"));
    assert!(!stdout.contains("brown quick fox"));

    let (_, stdout, _) = run_on(&db, &["search", "fox -quick", "-p", &password]);
    assert!(!stdout.contains("brown quick fox"), "{stdout}");
    assert!(!stdout.contains("The quick brown fox"), "{stdout}");

    let (_, stdout, _) = run_on(&db, &["search", "created:>2001-01-01 brown", "-p", &password]);
    assert!(stdout.contains("The quick brown fox"), "{stdout}");
}

/// A real backup written by this client, kept so that a change to the format shows up
/// here. The web app's restore has been run against this file too.
#[test]
fn a_backup_this_client_wrote_restores() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let backup = fixtures.join("tui-v3.jottery-backup");
    let password = fs::read_to_string(fixtures.join("tui-v3.jottery-backup.password")).unwrap();

    let (dir, db) = create_test_env();
    let (ok, stdout, stderr) = run_on(&db, &[
        "restore-backup", "-i", backup.to_str().unwrap(), "-p", &password,
    ]);
    assert!(ok, "{stdout}\n{stderr}");

    let (ok, stdout, stderr) = run_on(&db, &["show", "0424546f", "-p", &password]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("A note from the TUI, with a café and 日本語"), "{stdout}");
    assert!(stdout.contains("work, cross-client"), "{stdout}");

    let saved = dir.path().join("hello.txt");
    let (ok, _, stderr) = run_on(&db, &[
        "save-attachment", "0424546f", "-o", saved.to_str().unwrap(), "-p", &password,
    ]);
    assert!(ok, "{stderr}");
    assert_eq!(fs::read_to_string(saved).unwrap(), "attachment body");

    let (_, stdout, _) = run_on(&db, &["list", "--archived", "-p", &password]);
    assert!(stdout.contains("An archived note"), "{stdout}");

    let (ok, stdout, stderr) = run_on(&db, &["search", "--saved", "cross-client work", "-p", &password]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("A note from the TUI"), "{stdout}");

    let (ok, _, stderr) = run_on(&db, &["search", "--saved", "no such search", "-p", &password]);
    assert!(!ok);
    assert!(stderr.contains("no such search"), "{stderr}");
}

/// A vault in a folder of its own, with a remembered password and sidecar files.
fn vault_to_reset(name: &str) -> (TempDir, PathBuf, Vec<PathBuf>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(name);
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "To be erased");

    let (ok, _, stderr) = run_with_input(&db, &["--password-stdin", "store-password"], &format!("{password}\n"));
    assert!(ok, "{stderr}");

    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let mut shm = db.as_os_str().to_owned();
    shm.push("-shm");
    let sidecars = vec![PathBuf::from(wal), PathBuf::from(shm)];
    for sidecar in &sidecars {
        fs::write(sidecar, "left behind").unwrap();
    }

    (dir, db, sidecars)
}

#[test]
fn reset_takes_the_remembered_password_with_it() {
    // Not named *.db, which is what the sidecars used to depend on
    let (dir, db, sidecars) = vault_to_reset("vault.sqlite");
    assert!(dir.path().join(".jottery_remember").exists());

    let (ok, _, stderr) = run_on(&db, &["--reset", "--yes"]);

    assert!(ok, "{stderr}");
    assert!(!db.exists());
    assert!(sidecars.iter().all(|sidecar| !sidecar.exists()));
    assert!(!dir.path().join(".jottery_remember").exists());
    assert!(!dir.path().join(".jottery_remember.key").exists());
}

#[test]
fn reset_asks_first() {
    let (_dir, db, _) = vault_to_reset("jottery.db");

    let (ok, _, stderr) = run_with_input(&db, &["--reset"], "no\n");
    assert!(!ok);
    assert!(stderr.contains("DELETE"), "{stderr}");
    assert!(db.exists());

    // A script with no answer to give changes nothing either
    let (ok, _, _) = run_on(&db, &["--reset"]);
    assert!(!ok);
    assert!(db.exists());

    let (ok, _, stderr) = run_with_input(&db, &["--reset"], "DELETE\n");
    assert!(ok, "{stderr}");
    assert!(!db.exists());
}

#[test]
fn an_export_is_private_and_does_not_replace_a_file_unasked() {
    let (dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Decrypted in the export");
    let output = dir.path().join("notes.json");
    let path = output.to_str().unwrap();

    let (ok, _, stderr) = run_on(&db, &["export", "-o", path, "-p", &password]);
    assert!(ok, "{stderr}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&output).unwrap().permissions().mode() & 0o777, 0o600);
    }

    fs::write(&output, "kept").unwrap();
    let (ok, _, _) = run_on(&db, &["export", "-o", path, "-p", &password]);
    assert!(!ok);
    assert_eq!(fs::read_to_string(&output).unwrap(), "kept");

    let (ok, _, stderr) = run_on(&db, &["export", "-o", path, "-p", &password, "--force"]);
    assert!(ok, "{stderr}");
    assert!(fs::read_to_string(&output).unwrap().contains("Decrypted in the export"));
}

/// A backup holds every encrypted note and what's needed to try passwords against them.
#[test]
fn a_backup_is_private_and_does_not_replace_a_file_unasked() {
    let (dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Kept in the backup");
    let output = dir.path().join("vault.jottery-backup");
    let path = output.to_str().unwrap();

    let (ok, _, stderr) = run_on(&db, &["backup", "-o", path, "-p", &password]);
    assert!(ok, "{stderr}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&output).unwrap().permissions().mode() & 0o777, 0o600);
    }

    fs::write(&output, "kept").unwrap();
    let (ok, _, stderr) = run_on(&db, &["backup", "-o", path, "-p", &password]);
    assert!(!ok);
    assert!(stderr.contains("--force"), "{stderr}");
    assert_eq!(fs::read_to_string(&output).unwrap(), "kept");

    let (ok, _, stderr) = run_on(&db, &["backup", "-o", path, "-p", &password, "--force"]);
    assert!(ok, "{stderr}");
    assert!(fs::read_to_string(&output).unwrap().contains("\"version\""));
}

/// A request as `account_server` saw it: its first line and its body.
type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>;

/// Stands in for the account routes on a loopback address, and records what it's asked.
fn account_server() -> (String, Seen) {
    stub_server(|line, _| {
        let reply = if line.starts_with("POST /api/v1/user/login") {
            r#"{"sessionId":"session","expiresAt":"2031-01-01T00:00:00Z"}"#
        } else if line.starts_with("GET /api/v1/user/account") {
            r#"{"email":"someone@example.com","noteCount":12,"attachmentCount":3,"storageUsedBytes":2097152,"storageQuotaMb":1000}"#
        } else {
            "{}"
        };
        ("200 OK", reply.to_string())
    })
}

/// A server on a loopback address that answers each first line and body with a status
/// and a body. Without a status it says nothing, as one that can't be reached.
fn stub_server(answer: fn(&str, &str) -> (&'static str, String)) -> (String, Seen) {
    use std::io::Read;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Default::default();
    let recorded = seen.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();

            let mut received = Vec::new();
            let mut buffer = [0u8; 4096];
            let (line, body) = loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break (String::new(), String::new());
                }
                received.extend_from_slice(&buffer[..read]);

                let text = String::from_utf8_lossy(&received).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length: usize = head.to_lowercase().lines()
                    .find_map(|line| line.strip_prefix("content-length:").map(|value| value.trim().parse().unwrap()))
                    .unwrap_or(0);
                if body.len() >= length {
                    break (head.lines().next().unwrap_or("").to_string(), body.to_string());
                }
            };

            let (status, reply) = answer(&line, &body);
            recorded.lock().unwrap().push((line, body));
            if status.is_empty() {
                continue;
            }

            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len(),
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    (endpoint, seen)
}

/// A sync server that has lost every file it's sent, and won't take them again.
fn server_that_loses_files(line: &str, body: &str) -> (&'static str, String) {
    use serde_json::{json, Value};

    if line.starts_with("GET /api/v1/auth/wrapped-key") {
        return ("404 Not Found", "{}".to_string());
    }
    if line.contains("/auth/register-device") {
        let id = uuid::Uuid::new_v4().to_string();
        let device = json!({
            "apiKey": "device-api-key", "clientId": id, "userId": id, "deviceName": "test",
            "createdAt": "2026-01-01T00:00:00Z",
        });
        return ("200 OK", device.to_string());
    }
    if line.contains("/sync/pull") {
        let page = json!({ "notes": [], "deletions": [], "attachments": [], "syncedAt": "2026-01-01T00:00:00Z" });
        return ("200 OK", page.to_string());
    }
    if !line.contains("/sync/push") {
        return ("200 OK", "{}".to_string());
    }

    let push: Value = serde_json::from_str(body).unwrap();
    let notes = push["notes"].as_array().unwrap();
    if notes.is_empty() {
        return ("500 Internal Server Error", "{}".to_string());
    }
    let accepted: Vec<Value> = notes.iter()
        .map(|note| json!({ "id": note["id"], "syncedAt": "2026-01-01T00:00:00Z" }))
        .collect();
    let lost: Vec<Value> = notes.iter()
        .map(|note| {
            let files: Vec<&Value> = note["attachments"].as_array().unwrap().iter().map(|file| &file["id"]).collect();
            json!({ "noteId": note["id"], "attachmentIds": files })
        })
        .collect();
    ("200 OK", json!({ "accepted": accepted, "attachmentWarnings": lost }).to_string())
}

#[test]
fn a_sync_that_leaves_a_file_behind_fails() {
    let (dir, db) = create_test_env();
    let (endpoint, seen) = stub_server(server_that_loses_files);
    let password = uuid::Uuid::new_v4().to_string();
    let account_password = uuid::Uuid::new_v4().to_string();
    let id = vault_with_note(&db, &password, "With a file");
    let file = dir.path().join("plan.txt");
    fs::write(&file, "the plan").unwrap();
    let (ok, _, stderr) = run_on(&db, &["attach", &id, file.to_str().unwrap(), "-p", &password]);
    assert!(ok, "{stderr}");
    let (ok, _, stderr) = run_on(&db, &[
        "register-device", "-s", &endpoint, "-e", "someone@example.com", "-p", &account_password, "-k", &password,
    ]);
    assert!(ok, "{stderr}");

    let (ok, stdout, stderr) = run_on(&db, &["sync", "-p", &password]);

    assert!(!ok, "{stdout}");
    assert!(stderr.contains("Sync failed") && stderr.contains("500"), "{stderr}");
    assert!(!stdout.contains('✓'), "{stdout}");
    assert!(seen.lock().unwrap().iter().any(|(line, _)| line.contains("/sync/pull")), "the pull still went ahead");
}

/// By the sync itself, by a note that is added, and by a change to one
#[test]
fn a_command_whose_sync_fails_says_why_in_one_sentence() {
    let (dir, db) = create_test_env();
    let (endpoint, _) = stub_server(|line, body| match server_that_loses_files(line, body) {
        _ if line.contains("/sync/") => ("500 Internal Server Error", "{}".to_string()),
        answer => answer,
    });
    let password = uuid::Uuid::new_v4().to_string();
    let account_password = uuid::Uuid::new_v4().to_string();
    let id = vault_with_note(&db, &password, "A note");
    let file = dir.path().join("plan.txt");
    fs::write(&file, "the plan").unwrap();
    run_on(&db, &["register-device", "-s", &endpoint, "-e", "someone@example.com", "-p", &account_password, "-k", &password]);

    for (args, input) in [(vec!["sync"], ""), (vec!["note"], "Another"), (vec!["attach", &id, file.to_str().unwrap()], "")] {
        let (_, _, stderr) = run_with_input(&db, &[&args[..], &["-p", &password]].concat(), input);
        let said = stderr.lines().find(|line| line.contains("Sync failed")).unwrap_or_else(|| panic!("{args:?}: {stderr}"));
        assert!(!said.contains(": :") && !said.trim_end().ends_with(':'), "{args:?}: {said}");
    }
}

/// The commands that change something, and then sync
fn changing_commands<'a>(id: &'a str, file: &'a str) -> [Vec<&'a str>; 4] {
    [vec!["archive", id], vec!["unarchive", id], vec!["attach", id, file], vec!["note"]]
}

/// Another device has upgraded the account, and this one hasn't got its key yet. To update would help nobody
#[test]
fn a_command_that_changes_something_says_that_the_password_is_needed_and_not_an_update() {
    static IS_UPGRADED: AtomicBool = AtomicBool::new(false);
    let (dir, db) = create_test_env();
    let (endpoint, seen) = stub_server(|line, body| match line {
        _ if !IS_UPGRADED.load(Ordering::SeqCst) => server_that_loses_files(line, body),
        _ if line.starts_with("GET /api/v2/vault ") => {
            // Under a password that isn't this vault's
            let shared: serde_json::Value = serde_json::from_str(include_str!("../../docs/sealed-item-fixture.json")).unwrap();
            let vault = serde_json::json!({
                "state": "ready", "generation": 1, "keyId": shared["keyId"], "wrappedKey": shared["wrapped"][0]["blob"],
                "keyUpdatedAt": "2027-01-01T10:00:00Z", "move": null, "sealedSync": true,
            });
            ("200 OK", vault.to_string())
        }
        _ if line.contains("/sync/") => ("426 Upgrade Required", "{}".to_string()),
        _ => server_that_loses_files(line, body),
    });
    let (password, account_password) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    let id = vault_with_note(&db, &password, "A note");
    let file = dir.path().join("plan.txt");
    fs::write(&file, "the plan").unwrap();
    run_on(&db, &["register-device", "-s", &endpoint, "-e", "someone@example.com", "-p", &account_password, "-k", &password]);
    IS_UPGRADED.store(true, Ordering::SeqCst);

    for args in changing_commands(&id, file.to_str().unwrap()) {
        seen.lock().unwrap().clear();
        let (ok, _, stderr) = run_with_input(&db, &[&args[..], &["-p", &password]].concat(), "Another");
        assert!(ok, "{args:?}: {stderr}");
        assert!(!stderr.contains("Jottery needs updating"), "{args:?}: {stderr}");
        assert!(stderr.contains("Your notes password is needed") && stderr.contains("Start jottery without a command"), "{args:?}: {stderr}");
        assert!(!seen.lock().unwrap().iter().any(|(line, _)| line.contains("/sync/push")), "{args:?}: it can't be taken");

        let (show, stored) = match args[0] {
            "archive" => (vec!["list", "--archived"], "A note"),
            "unarchive" => (vec!["list"], "A note"),
            "attach" => (vec!["show", &id], "plan.txt"),
            _ => (vec!["list"], "Another"),
        };
        let (_, stdout, _) = run_on(&db, &[&show[..], &["-p", &password]].concat());
        assert!(stdout.contains(stored), "{args:?} isn't stored: {stdout}");
    }
}

/// With a server that knows no sealed sync and fails, and with none that can be reached
#[test]
fn a_command_that_changes_something_says_no_more_than_before_if_the_account_needs_nothing() {
    static IS_DOWN: AtomicBool = AtomicBool::new(false);
    let (dir, db) = create_test_env();
    let (endpoint, _) = stub_server(|line, body| match line {
        _ if IS_DOWN.load(Ordering::SeqCst) => ("", String::new()),
        _ if line.contains("/api/v2/") => ("404 Not Found", "{}".to_string()),
        _ if line.contains("/sync/push") => ("500 Internal Server Error", "{}".to_string()),
        _ => server_that_loses_files(line, body),
    });
    let (password, account_password) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    let id = vault_with_note(&db, &password, "A note");
    let file = dir.path().join("plan.txt");
    fs::write(&file, "the plan").unwrap();
    run_on(&db, &["register-device", "-s", &endpoint, "-e", "someone@example.com", "-p", &account_password, "-k", &password]);

    for is_down in [false, true] {
        IS_DOWN.store(is_down, Ordering::SeqCst);
        for args in changing_commands(&id, file.to_str().unwrap()) {
            let (ok, _, stderr) = run_with_input(&db, &[&args[..], &["-p", &password]].concat(), "Another");
            let lines: Vec<&str> = stderr.lines().filter(|line| !line.is_empty() && !line.contains("--password-stdin")).collect();
            let expected = if args[0] == "note" { 2 } else { 1 };
            assert!(ok && lines.len() == expected && lines[0].starts_with("⚠ Sync failed: "), "{args:?}, down: {is_down}: {stderr}");
        }
    }
}

#[test]
fn account_info_shows_what_the_server_holds() {
    let (_dir, db) = create_test_env();
    let (endpoint, _) = account_server();
    let password = uuid::Uuid::new_v4().to_string();

    let (ok, stdout, stderr) = run_on(&db, &[
        "account", "info", "-s", &endpoint, "-e", "someone@example.com", "-p", &password,
    ]);

    assert!(ok, "{stderr}");
    assert!(stdout.contains("someone@example.com"), "{stdout}");
    assert!(stdout.contains("12"), "{stdout}");
    assert!(stdout.contains("2.0"), "{stdout}");
    assert!(stdout.contains("1000"), "{stdout}");
}

#[test]
fn deleting_from_the_server_needs_the_email_typed() {
    for (command, path) in [("delete-notes", "/api/v1/user/notes"), ("delete", "/api/v1/user/account")] {
        let (_dir, db) = create_test_env();
        let (endpoint, seen) = account_server();
        let password = uuid::Uuid::new_v4().to_string();
        let args = ["account", command, "-s", &endpoint, "-e", "someone@example.com", "-p", &password];
        let deletions = || seen.lock().unwrap().iter().filter(|(line, _)| line.starts_with("DELETE")).cloned().collect::<Vec<_>>();

        let (ok, _, _) = run_with_input(&db, &args, "yes\n");
        assert!(!ok);
        assert!(deletions().is_empty());

        let (ok, _, stderr) = run_with_input(&db, &args, "someone@example.com\n");
        assert!(ok, "{stderr}");
        let sent = deletions();
        assert!(sent[0].0.starts_with(&format!("DELETE {path} ")), "{:?}", sent[0]);
        assert!(sent[0].1.contains(&password), "the server asks for the password again");
    }
}

#[test]
fn colours_can_be_named_and_given_to_tags() {
    let (_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Colourful");

    let (ok, _, stderr) = run_on(&db, &["colours", "name", "red", "Urgent", "-p", &password]);
    assert!(ok, "{stderr}");

    // A colour can go by its new name
    let (ok, _, stderr) = run_on(&db, &["colours", "tag", "#Work", "urgent", "-p", &password]);
    assert!(ok, "{stderr}");

    let (ok, stdout, stderr) = run_on(&db, &["colours", "list", "-p", &password]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("red: Urgent"), "{stdout}");
    assert!(stdout.contains("#work: red"), "{stdout}");

    let (ok, _, stderr) = run_on(&db, &["colours", "tag", "work", "no-such-colour", "-p", &password]);
    assert!(!ok);
    assert!(stderr.contains("no-such-colour"), "{stderr}");

    let (ok, _, stderr) = run_on(&db, &["colours", "tag", "work", "none", "-p", &password]);
    assert!(ok, "{stderr}");
    let (_, stdout, _) = run_on(&db, &["colours", "list", "-p", &password]);
    assert!(!stdout.contains("#work"), "{stdout}");
}

#[test]
fn doctor_passes_a_healthy_vault() {
    let (_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Fine");

    let (ok, stdout, stderr) = run_on(&db, &["doctor", "-p", &password]);

    assert!(ok, "{stderr}");
    assert!(stdout.contains('1'), "{stdout}");
}

#[test]
fn debug_goes_to_stderr_and_leaves_the_output_alone() {
    let (_temp_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Hello");

    let (ok, stdout, stderr) = run_on(&db, &["--debug", "list", "-p", &password]);

    assert!(ok, "{stderr}");
    assert!(stderr.contains("Opening database"), "the filter should match this crate: {stderr}");
    assert!(!stdout.contains("Opening database"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn the_debug_log_is_private_and_holds_no_password() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Hello");

    let log = dir.path().join("debug.log");
    fs::write(&log, "").unwrap();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();

    let (ok, _, stderr) = run_on(&db, &["--debug-log", log.to_str().unwrap(), "list", "-p", &password]);
    assert!(ok, "{stderr}");

    assert_eq!(fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
    let contents = fs::read_to_string(&log).unwrap();
    assert!(contents.contains("Opening database"), "{contents}");
    assert!(!contents.contains(&password));
}

/// Run jottery with these extra environment variables.
fn run_with_env(db: &Path, args: &[&str], env: &[(&str, &str)], input: &str) -> (bool, String, String) {
    let mut child = Command::new(get_binary_path())
        .env("JOTTERY_DB_PATH", db)
        .envs(env.iter().copied())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("jottery should start");

    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();

    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn a_password_can_come_from_stdin_and_a_piped_note_after_it() {
    let (_temp_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();

    let input = format!("{password}\nWritten through a pipe");
    let (ok, _, stderr) = run_with_input(&db, &["--password-stdin", "note"], &input);
    assert!(ok, "{stderr}");
    assert!(!stderr.contains("--password"), "{stderr}");

    let (ok, stdout, stderr) = run_with_input(&db, &["--password-stdin", "list"], &format!("{password}\n"));
    assert!(ok, "{stderr}");
    assert!(stdout.contains("Written through a pipe"), "{stdout}");
}

#[test]
fn a_password_can_come_from_the_environment() {
    let (dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Hello");

    let output = dir.path().join("export.json");
    let (ok, _, stderr) = run_with_env(
        &db,
        &["export", "-o", output.to_str().unwrap()],
        &[("JOTTERY_PASSWORD", &password)],
        "",
    );

    assert!(ok, "{stderr}");
    assert!(fs::read_to_string(output).unwrap().contains("Hello"));
}

/// Scripts keep working, but a password on the command line shows in `ps` and history.
#[test]
fn a_password_on_the_command_line_still_works_and_says_why_it_should_not() {
    let (_temp_dir, db) = create_test_env();
    let password = uuid::Uuid::new_v4().to_string();
    vault_with_note(&db, &password, "Hello");

    let (ok, _, stderr) = run_on(&db, &["list", "-p", &password]);

    assert!(ok, "{stderr}");
    assert!(stderr.contains("--password-stdin"), "{stderr}");
}

#[test]
fn output_to_a_pipe_keeps_the_note_exact() {
    let (dir, _) = create_test_env();
    let db = dir.path().join("test.db");
    let password = uuid::Uuid::new_v4().to_string();
    let content = "Coloured \u{1b}[31mtext\u{1b}[0m";
    let id = vault_with_note(&db, &password, content);

    let (ok, stdout, _) = run_on(&db, &["show", &id, "-p", &password]);

    assert!(ok);
    assert!(stdout.contains(content));
}

#[test]
fn archiving_from_the_command_line() {
    let (dir, _) = create_test_env();
    let db = dir.path().join("test.db");
    let password = uuid::Uuid::new_v4().to_string();
    let id = vault_with_note(&db, &password, "Finished with this");

    assert!(run_on(&db, &["archive", &id, "-p", &password]).0);

    assert!(!run_on(&db, &["list", "-p", &password]).1.contains("Finished with this"));
    assert!(run_on(&db, &["list", "--archived", "-p", &password]).1.contains("Finished with this"));

    assert!(run_on(&db, &["unarchive", &id, "-p", &password]).0);

    assert!(run_on(&db, &["list", "-p", &password]).1.contains("Finished with this"));
}

#[test]
fn attaching_and_saving_from_the_command_line() {
    let (dir, _) = create_test_env();
    let db = dir.path().join("test.db");
    let password = uuid::Uuid::new_v4().to_string();
    let id = vault_with_note(&db, &password, "With a file");

    let source = dir.path().join("source.txt");
    fs::write(&source, "attached").unwrap();
    let (ok, _, stderr) = run_on(&db, &["attach", &id, source.to_str().unwrap(), "-p", &password]);
    assert!(ok, "{stderr}");

    assert!(run_on(&db, &["show", &id, "-p", &password]).1.contains("source.txt"));

    let saved = dir.path().join("saved.txt");
    let (ok, _, stderr) = run_on(&db, &["save-attachment", &id, "-o", saved.to_str().unwrap(), "-p", &password]);
    assert!(ok, "{stderr}");
    assert_eq!(fs::read_to_string(saved).unwrap(), "attached");
}

