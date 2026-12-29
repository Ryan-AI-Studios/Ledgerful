//! 0758: `index --semantic` saves whole files in portions, so an interrupted run
//! keeps its work and the next one asks only for the rest.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ledgerful::state::storage_cozo::CozoStorage;
use serial_test::serial;
use tempfile::TempDir;

use crate::common::setup_git_repo;

/// Two files of this many functions fill a portion (512 snippets or more), in
/// whole requests of 8.
const FUNCTIONS: usize = 300;
/// The requests of one such portion.
const PORTION_REQUESTS: usize = 2 * FUNCTIONS / 8;

#[derive(Default)]
struct Served {
    /// Requests that are still answered; `None` answers all.
    allow: Option<usize>,
    /// Leave the others without an answer instead of refusing them.
    hang: bool,
    hanging: usize,
    /// The inputs of the answered requests.
    inputs: Vec<String>,
}

/// An embedding server whose vectors depend on the model name and the input.
struct FakeServer {
    url: String,
    served: Arc<Mutex<Served>>,
}

impl FakeServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let served = Arc::new(Mutex::new(Served::default()));
        let shared = Arc::clone(&served);
        // Lives until the test process ends.
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || answer(stream, &shared));
            }
        });
        Self { url, served }
    }

    fn allow(&self, requests: Option<usize>) {
        self.served.lock().expect("lock").allow = requests;
    }

    /// The inputs answered since the last call.
    fn take_inputs(&self) -> Vec<String> {
        let mut inputs = std::mem::take(&mut self.served.lock().expect("lock").inputs);
        inputs.sort();
        inputs
    }
}

fn answer(mut stream: TcpStream, served: &Mutex<Served>) {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    let body = loop {
        match stream.read(&mut buffer) {
            // A reachability probe closes without a request.
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
        let Some(head_end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0);
        if request.len() >= head_end + 4 + length {
            break request[head_end + 4..head_end + 4 + length].to_vec();
        }
    };
    let body: serde_json::Value = serde_json::from_slice(&body).expect("request body");
    let model = body["model"].as_str().unwrap_or_default();
    let inputs: Vec<String> = body["input"]
        .as_array()
        .expect("input")
        .iter()
        .map(|input| input.as_str().expect("text").to_string())
        .collect();

    // Each run first asks for the width with this one text; it is not counted.
    let width_check = inputs == ["ping"];
    let refused = {
        let mut served = served.lock().expect("lock");
        match served.allow {
            _ if width_check => false,
            Some(0) if served.hang => {
                served.hanging += 1;
                drop(served);
                std::thread::sleep(Duration::from_secs(120));
                return;
            }
            Some(0) => true,
            allow => {
                served.allow = allow.map(|n| n - 1);
                served.inputs.extend(inputs.iter().cloned());
                false
            }
        }
    };
    let (status, reply) = if refused {
        ("500 Internal Server Error", "stopped".to_string())
    } else {
        let data: Vec<serde_json::Value> = inputs
            .iter()
            .map(|input| {
                let sum = model.bytes().chain(input.bytes()).fold(7u32, |sum, byte| {
                    sum.wrapping_mul(31).wrapping_add(u32::from(byte))
                });
                serde_json::json!({
                    "embedding": [1.0, f64::from(sum % 997) / 997.0, f64::from(sum % 101) / 101.0]
                })
            })
            .collect();
        ("200 OK", serde_json::json!({ "data": data }).to_string())
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn run_in(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(args)
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn ledgerful {args:?}: {e}"))
}

/// Stdout and stderr as one line, without the frame of an error report.
fn text(output: &Output) -> String {
    format!(
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .replace(['│', '|'], " ")
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

fn succeed(root: &Path, args: &[&str]) -> String {
    let output = run_in(root, args);
    assert!(output.status.success(), "{args:?}: {}", text(&output));
    text(&output)
}

fn fail(root: &Path, args: &[&str]) -> String {
    let output = run_in(root, args);
    assert!(!output.status.success(), "{args:?}: {}", text(&output));
    text(&output)
}

/// One request at a time, so that it is known which ones the server answered.
const ONE_BY_ONE: &str = "--concurrency=1";

fn set_model(root: &Path, url: &str, model: &str) {
    // The last table of the file, so that it replaces none of the template's.
    let path = root.join(".ledgerful").join("config.toml");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut kept = String::new();
    let mut in_local = false;
    for line in existing.lines() {
        if line.trim().starts_with('[') {
            in_local = line.trim() == "[local_model]";
        }
        if !in_local {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept.push_str(&format!(
        "[local_model]\nbase_url = \"{url}\"\nembedding_model = \"{model}\"\ndimensions = 3\ntimeout_secs = 30\n"
    ));
    fs::write(path, kept).expect("config");
}

/// A repository with one source file for each count of functions.
fn repo(server: &FakeServer, files: &[usize]) -> TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).expect("src");
    for (file, &functions) in files.iter().enumerate() {
        let source: String = (0..functions)
            .map(|i| format!("pub fn part_{file}_{i}() {{ let _v = {i}; }}\n"))
            .collect();
        fs::write(root.join("src").join(format!("m{file}.rs")), source).expect("source");
    }
    succeed(root, &["init"]);
    set_model(root, &server.url, "model-a");
    tmp
}

fn store_path(root: &Path) -> std::path::PathBuf {
    root.join(".ledgerful").join("state").join("ledger.cozo")
}

/// `(snippet rows, hash rows)`, each in key order.
fn stored(root: &Path) -> (Vec<String>, Vec<String>) {
    let storage = CozoStorage::new_read_only(&store_path(root)).expect("store");
    let rows = |script: &str| -> Vec<String> {
        storage
            .run_script(script)
            .expect(script)
            .rows
            .iter()
            .map(|row| format!("{row:?}"))
            .collect()
    };
    (
        rows(
            "?[file_path, name, line_offset, embedding] := *snippet_embedding{file_path, name, line_offset, embedding}",
        ),
        rows("?[file_path, content_hash] := *semantic_file_hash{file_path, content_hash}"),
    )
}

fn has_vector_index(root: &Path) -> bool {
    CozoStorage::new_read_only(&store_path(root))
        .expect("store")
        .get_indices("snippet_embedding")
        .expect("indices")
        .iter()
        .any(|name| name == "snippet_idx")
}

#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn an_interrupted_index_keeps_finished_files__slow() {
    let server = FakeServer::start();
    let files = [FUNCTIONS; 4];
    let whole = repo(&server, &files);
    succeed(whole.path(), &["index", "--semantic"]);
    let all_inputs = server.take_inputs();
    assert_eq!(all_inputs.len(), 4 * FUNCTIONS);

    let cut = repo(&server, &files);
    server.allow(Some(PORTION_REQUESTS));
    let message = fail(cut.path(), &["index", "--semantic", ONE_BY_ONE]);
    assert!(
        message.contains("2 of the 4 files of this run are saved"),
        "{message}"
    );
    assert!(message.contains("same command"), "{message}");
    let (rows, hashes) = stored(cut.path());
    assert_eq!((rows.len(), hashes.len()), (2 * FUNCTIONS, 2));
    assert!(has_vector_index(cut.path()));
    let mut inputs = server.take_inputs();

    // A second failure counts the files of its own run.
    server.allow(Some(0));
    let message = fail(cut.path(), &["index", "--semantic", ONE_BY_ONE]);
    assert!(
        message.contains("0 of the 2 files of this run are saved"),
        "{message}"
    );

    server.allow(None);
    succeed(cut.path(), &["index", "--semantic"]);
    let rest = server.take_inputs();
    assert_eq!(rest.len(), 2 * FUNCTIONS, "only the missing files");
    inputs.extend(rest);
    inputs.sort();
    assert_eq!(inputs, all_inputs);
    assert_eq!(stored(cut.path()), stored(whole.path()));
}

#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn an_interrupted_full_run_is_continued_by_the_next_one__slow() {
    let server = FakeServer::start();
    let files = [FUNCTIONS; 4];
    let cut = repo(&server, &files);
    succeed(cut.path(), &["index", "--semantic"]);
    let (old_rows, _) = stored(cut.path());

    set_model(cut.path(), &server.url, "model-b");
    server.allow(Some(PORTION_REQUESTS));
    let message = fail(cut.path(), &["index", "--semantic", "--full", ONE_BY_ONE]);
    assert!(
        message.contains("2 of the 4 files of this run are saved"),
        "{message}"
    );
    let (rows, hashes) = stored(cut.path());
    assert_eq!(
        rows.len(),
        old_rows.len(),
        "old vectors serve until replaced"
    );
    assert_eq!(hashes.len(), 2, "files not done again count as not done");
    server.take_inputs();

    server.allow(None);
    succeed(cut.path(), &["index", "--semantic", "--full"]);
    assert_eq!(server.take_inputs().len(), 2 * FUNCTIONS);
    let whole = repo(&server, &files);
    set_model(whole.path(), &server.url, "model-b");
    succeed(whole.path(), &["index", "--semantic"]);
    assert_eq!(stored(cut.path()), stored(whole.path()));
    server.take_inputs();

    // The finished run left no mark: the next one does everything again.
    succeed(cut.path(), &["index", "--semantic", "--full"]);
    assert_eq!(server.take_inputs().len(), 4 * FUNCTIONS);
}

#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn a_full_run_starts_over_after_another_model_or_a_completed_run__slow() {
    let server = FakeServer::start();
    let files = [FUNCTIONS; 4];
    let tmp = repo(&server, &files);
    let root = tmp.path();
    succeed(root, &["index", "--semantic"]);
    let interrupt = || {
        server.allow(Some(PORTION_REQUESTS));
        fail(root, &["index", "--semantic", "--full", ONE_BY_ONE]);
        server.allow(None);
        server.take_inputs();
    };

    // Another model: nothing of the unfinished run counts.
    interrupt();
    set_model(root, &server.url, "model-b");
    succeed(root, &["index", "--semantic", "--full"]);
    assert_eq!(server.take_inputs().len(), 4 * FUNCTIONS);

    // A plain run finishes the work and removes the mark.
    interrupt();
    succeed(root, &["index", "--semantic"]);
    assert_eq!(server.take_inputs().len(), 2 * FUNCTIONS);
    succeed(root, &["index", "--semantic", "--full"]);
    assert_eq!(server.take_inputs().len(), 4 * FUNCTIONS);
}

#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn a_killed_run_keeps_what_it_saved_on_the_way__slow() {
    let server = FakeServer::start();
    // Seven portions pass the 4,096 snippets of a save; the eighth never ends.
    let tmp = repo(&server, &[FUNCTIONS; 16]);
    let root = tmp.path();
    {
        let mut served = server.served.lock().expect("lock");
        served.allow = Some(7 * PORTION_REQUESTS);
        served.hang = true;
    }
    // A save is one transaction: the store has grown and its journal is gone.
    let store = store_path(root);
    let size = || fs::metadata(&store).expect("store").len();
    let size_before = size();
    let journal = store.with_extension("cozo-journal");
    let saved = || size() > size_before + 256 * 1024 && !journal.exists();

    let mut child = Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(["index", "--semantic", ONE_BY_ONE])
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    let started = Instant::now();
    while server.served.lock().expect("lock").hanging == 0 || !saved() {
        let ended = child.try_wait().expect("child state");
        if ended.is_some() || started.elapsed() > Duration::from_secs(90) {
            let _ = child.kill();
            panic!("no save, or no eighth portion: {ended:?}, {} bytes", size());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().expect("kill");
    child.wait().expect("wait");
    // Usually 14 files; fewer when a slow machine saved by time before.
    let (rows, hashes) = stored(root);
    let files = hashes.len();
    assert!((2..=14).contains(&files), "{files} files");
    assert_eq!(rows.len(), files * FUNCTIONS);

    server.take_inputs();
    server.allow(None);
    succeed(root, &["index", "--semantic"]);
    assert_eq!(server.take_inputs().len(), (16 - files) * FUNCTIONS);
    let (rows, hashes) = stored(root);
    assert_eq!((rows.len(), hashes.len()), (16 * FUNCTIONS, 16));
    assert!(has_vector_index(root));
}

#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn a_file_larger_than_a_portion_is_saved_whole_or_not_at_all__slow() {
    let server = FakeServer::start();
    let tmp = repo(&server, &[700]);
    let root = tmp.path();

    server.allow(Some(10));
    let message = fail(root, &["index", "--semantic", ONE_BY_ONE]);
    assert!(
        message.contains("0 of the 1 files of this run are saved"),
        "{message}"
    );
    assert_eq!(stored(root), (Vec::new(), Vec::new()));

    server.allow(None);
    succeed(root, &["index", "--semantic"]);
    let (rows, hashes) = stored(root);
    assert_eq!((rows.len(), hashes.len()), (700, 1));
    assert!(has_vector_index(root));
}

#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn search_in_a_moved_repository_names_the_command_that_helps__slow() {
    let server = FakeServer::start();
    let tmp = repo(&server, &[2]);
    let root = tmp.path();
    succeed(root, &["index", "--semantic"]);

    // Keys of another folder, as an older release stored them.
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let prefix = format!("{}/", elsewhere.path().to_string_lossy().replace('\\', "/"));
    {
        let storage = CozoStorage::new(&store_path(root)).expect("store");
        let params = std::collections::BTreeMap::from([(
            "prefix".to_string(),
            cozo::DataValue::from(prefix.as_str()),
        )]);
        storage
            .run_script_with_params(
                "?[file_path, name, line_offset, embedding] := *snippet_embedding{file_path: old, name, line_offset, embedding}, !starts_with(old, $prefix), file_path = concat($prefix, old) :put snippet_embedding",
                params.clone(),
                cozo::ScriptMutability::Mutable,
            )
            .expect("foreign rows");
        storage
            .run_script_with_params(
                "?[file_path, name, line_offset] := *snippet_embedding{file_path, name, line_offset}, !starts_with(file_path, $prefix) :rm snippet_embedding {file_path, name, line_offset}",
                params,
                cozo::ScriptMutability::Mutable,
            )
            .expect("drop local rows");
    }

    let found = succeed(root, &["search", "--semantic", "part"]);
    assert!(found.contains("moved or renamed"), "{found}");
    assert!(
        found.contains("Run `ledgerful index --semantic` to index this folder"),
        "{found}"
    );

    succeed(root, &["index", "--semantic"]);
    let found = succeed(root, &["search", "--semantic", "part"]);
    assert!(found.contains("Semantic Search Results"), "{found}");
    assert!(!found.contains("moved or renamed"), "{found}");
}

#[test]
#[serial(test)]
fn index_completes_a_state_directory_without_state() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("lib.rs"), "pub fn here() {}\n").expect("source");
    fs::create_dir(root.join(".ledgerful")).expect("empty state directory");

    succeed(root, &["index"]);
    assert!(root.join(".ledgerful/state/ledger.db").exists());
}

/// 0839: the steps beside `--semantic` run after it, and stdout under `--json`
/// is the document of the last part.
#[test]
#[serial(test)]
#[allow(non_snake_case)]
fn steps_beside_semantic_run_after_it__slow() {
    let server = FakeServer::start();
    let tmp = repo(&server, &[2]);
    let root = tmp.path();
    let output = run_in(
        root,
        &["index", "--docs", "--semantic", "--export-docs", "--json"],
    );
    assert!(output.status.success(), "{}", text(&output));
    let main: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&output)));
    assert!(main.get("scip").is_some(), "{main}");
    assert!(main.get("filesCandidates").is_none(), "{main}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("\"filesCandidates\""), "{stderr}");
    assert!(!server.take_inputs().is_empty());
    let exported = fs::read_dir(root.join(".ledgerful").join("docs")).map_or(0, Iterator::count);
    assert!(exported > 0);
}
