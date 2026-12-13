//! Time the release binary over MCP stdio and hold it to recorded figures.
//!
//! Usage: cargo run --release --example bench -- [BINARY] [--baseline FILE]
//!
//! Starts only BINARY (default `target/release/coordinationhub`), runs five
//! workloads, and compares each row with FILE (default
//! `examples/bench_baseline.txt`, the figures an earlier release recorded on
//! CI's Linux runner). A row fails when it takes longer than
//! `SLOWDOWN x baseline + SLACK_S`; any failed row exits 1. The loop count
//! comes from the baseline file so the rows match; COORDINATIONHUB_BENCH_RUNS
//! (default 3) sets the runs, and each row is their median. The figures are
//! only comparable on the machine class that recorded them.

use coordinationhub::json::{self, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    n: i64,
}

impl Server {
    fn start(mut command: Command) -> Server {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|err| panic!("cannot start {command:?}: {err}"));
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Server {
            child,
            stdin,
            stdout,
            n: 0,
        }
    }

    fn call(&mut self, method: &str, params: Option<Value>) {
        self.n += 1;
        let mut pairs = vec![
            ("jsonrpc", json::s("2.0")),
            ("id", json::i(self.n)),
            ("method", json::s(method)),
        ];
        if let Some(params) = params {
            pairs.push(("params", params));
        }
        writeln!(self.stdin, "{}", json::dumps(&json::obj(pairs))).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        if self.stdout.read_line(&mut line).unwrap_or(0) == 0 {
            panic!("closed during {method}");
        }
    }

    fn tool(&mut self, name: &str, arguments: Value) {
        self.call(
            "tools/call",
            Some(json::obj(vec![
                ("name", json::s(name)),
                ("arguments", arguments),
            ])),
        );
    }

    fn initialize(&mut self) {
        self.call(
            "initialize",
            Some(json::obj(vec![
                ("protocolVersion", json::s("2024-11-05")),
                ("capabilities", json::obj(vec![])),
                (
                    "clientInfo",
                    json::obj(vec![("name", json::s("bench")), ("version", json::s("0"))]),
                ),
            ])),
        );
    }

    fn close(mut self) {
        drop(self.stdin);
        let _ = self.child.wait();
    }
}

fn agent(id: &str) -> Value {
    json::obj(vec![("agent_id", json::s(id))])
}

fn child(id: &str, parent: &str) -> Value {
    json::obj(vec![
        ("agent_id", json::s(id)),
        ("parent_id", json::s(parent)),
    ])
}

type Work = fn(&mut Server, usize);

/// Time `work` on a fresh server. `setup` runs first and is not timed.
fn once(command: Command, loops: usize, setup: Option<Work>, work: Work) -> f64 {
    let mut server = Server::start(command);
    if let Some(setup) = setup {
        setup(&mut server, loops);
    }
    let start = Instant::now();
    work(&mut server, loops);
    let elapsed = start.elapsed().as_secs_f64();
    server.close();
    elapsed
}

fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = samples.len() / 2;
    if samples.len() % 2 == 1 {
        samples[mid]
    } else {
        (samples[mid - 1] + samples[mid]) / 2.0
    }
}

fn startup(server: &mut Server, _loops: usize) {
    server.initialize();
    server.tool("status", json::obj(vec![]));
}

/// The verify-4 workload: 450 agents registered flat under one parent.
fn status_450_setup(server: &mut Server, _loops: usize) {
    server.initialize();
    server.tool("register_agent", agent("p0"));
    for n in 1..450 {
        server.tool("register_agent", child(&format!("p{n}"), "p0"));
    }
}

fn status_450(server: &mut Server, _loops: usize) {
    for _ in 0..450 {
        server.tool("status", json::obj(vec![]));
    }
}

fn registers(server: &mut Server, loops: usize) {
    server.initialize();
    for n in 0..loops {
        server.tool("register_agent", agent(&format!("a{n}")));
    }
}

fn locks(server: &mut Server, loops: usize) {
    server.initialize();
    server.tool("register_agent", agent("holder"));
    for n in 0..loops {
        server.tool(
            "acquire_lock",
            json::obj(vec![
                ("document_path", json::s(format!("f{n}.txt"))),
                ("agent_id", json::s("holder")),
            ]),
        );
    }
}

fn tree(server: &mut Server, loops: usize) {
    server.initialize();
    server.tool("register_agent", agent("root"));
    for n in 0..loops {
        server.tool("register_agent", child(&format!("c{n}"), "root"));
    }
    for _ in 0..20 {
        server.tool("get_agent_tree", json::obj(vec![]));
    }
}

/// A row may take this many times its baseline figure...
const SLOWDOWN: f64 = 3.0;
/// ...plus this many seconds, so rows of a few milliseconds do not fail on
/// runner noise.
const SLACK_S: f64 = 0.02;

/// The recorded figures: `loops N`, then one `row_name seconds` per line.
/// Lines starting with `#` are comments.
struct Baseline {
    loops: usize,
    rows: Vec<(String, f64)>,
}

fn read_baseline(path: &PathBuf) -> Baseline {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("cannot read the baseline {}: {err}", path.display()));
    let mut loops = None;
    let mut rows = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(name), Some(value), None) = (parts.next(), parts.next(), parts.next()) else {
            panic!(
                "{}:{}: expected `name value`, got {line:?}",
                path.display(),
                n + 1
            );
        };
        if name == "loops" {
            loops = Some(value.parse().unwrap_or_else(|_| {
                panic!("{}:{}: loops must be a whole number", path.display(), n + 1)
            }));
        } else {
            let seconds: f64 = value.parse().unwrap_or_else(|_| {
                panic!(
                    "{}:{}: {name} must be a number of seconds",
                    path.display(),
                    n + 1
                )
            });
            rows.push((name.to_string(), seconds));
        }
    }
    Baseline {
        loops: loops.unwrap_or_else(|| panic!("{}: no `loops N` line", path.display())),
        rows,
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut args = std::env::args().skip(1);
    let mut binary: Option<PathBuf> = None;
    let mut baseline_path = root.join("examples").join("bench_baseline.txt");
    while let Some(arg) = args.next() {
        if arg == "--baseline" {
            baseline_path = PathBuf::from(args.next().expect("--baseline needs a file"));
        } else {
            binary = Some(PathBuf::from(arg));
        }
    }
    let binary = binary.unwrap_or_else(|| {
        root.join("target")
            .join("release")
            .join(format!("coordinationhub{}", std::env::consts::EXE_SUFFIX))
    });
    let baseline = read_baseline(&baseline_path);
    let loops = baseline.loops;
    let runs = env_usize("COORDINATIONHUB_BENCH_RUNS", 3);
    let tmp = std::env::temp_dir().join(format!(
        "chub-bench-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut rows: Vec<Value> = Vec::new();
    let mut all_within = true;
    let mut counter = 0;
    let mut measure = |name: String, setup: Option<Work>, work: Work| {
        let mut samples = Vec::new();
        for _ in 0..runs {
            counter += 1;
            let dir = tmp.join(format!("s{counter}"));
            std::fs::create_dir_all(&dir).unwrap();
            let mut command = Command::new(&binary);
            command
                .args(["serve-mcp", "--storage-dir"])
                .arg(&dir)
                .env_remove("COORDINATIONHUB_NOW")
                .env_remove("COORDINATIONHUB_PID")
                .env("COORDINATIONHUB_HOUSEKEEPING", "0");
            samples.push(once(command, loops, setup, work));
        }
        let seconds = median(samples);
        let recorded = baseline
            .rows
            .iter()
            .find(|(row, _)| *row == name)
            .map(|(_, s)| *s);
        let Some(recorded) = recorded else {
            panic!(
                "{} has no row {name}; add the figure CI measured",
                baseline_path.display()
            );
        };
        let limit = SLOWDOWN * recorded + SLACK_S;
        let within = seconds <= limit;
        all_within &= within;
        let round4 = |x: f64| (x * 10_000.0).round() / 10_000.0;
        rows.push(json::obj(vec![
            ("name", json::s(&name)),
            ("seconds", json::f(round4(seconds))),
            ("baseline_s", json::f(recorded)),
            ("limit_s", json::f(round4(limit))),
            ("within", json::b(within)),
        ]));
        println!(
            "{name}: {seconds:.4}s baseline {recorded:.4}s limit {limit:.4}s {}",
            if within { "ok" } else { "SLOWER" }
        );
    };
    measure("startup_and_status".into(), None, startup);
    measure("status_450".into(), Some(status_450_setup), status_450);
    measure(format!("register_x{loops}"), None, registers);
    measure(format!("lock_x{loops}"), None, locks);
    measure(format!("tree_x20_after_{loops}"), None, tree);
    println!(
        "{}",
        json::dumps(&json::obj(vec![
            ("loops", json::i(loops as i64)),
            ("runs", json::i(runs as i64)),
            ("rows", json::arr(rows)),
        ]))
    );
    let _ = std::fs::remove_dir_all(&tmp);
    std::process::exit(if all_within { 0 } else { 1 });
}
