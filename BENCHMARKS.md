# Benchmarks

## The gate (since 1.4.1)

`cargo run --release --example bench -- target/release/coordinationhub` starts only this binary, runs five workloads over MCP stdio (3 runs each, the median kept) and compares each row with `examples/bench_baseline.txt`. A row fails when it takes longer than three times its figure plus 0.02 s; CI's `benchmark-gate` job runs it on GitHub's `ubuntu-latest` runner on every pull request and push to `main`. `status_450` registers 450 agents under one parent before the clock starts and times 450 `status` calls.

The figures are 1.4.0's, as CI printed them (Benchmark gate run 46201405854, 28 November 2026, 200 loops). On the two runs before it the rows varied by up to 1.6 times, which is why the limit is three times the figure. Replace a figure only with one CI printed, in the pull request that explains why it moved.

| Operation | 1.4.0 seconds | Limit seconds |
| --- | ---: | ---: |
| startup and status | 0.0017 | 0.0251 |
| status x450 after 450 agents | 0.0140 | 0.0620 |
| register x200 | 0.0539 | 0.1817 |
| lock x200 | 0.0319 | 0.1157 |
| get_agent_tree x20 after 200 agents | 0.0700 | 0.2300 |

The figures hold only on that runner. On a Windows desktop the same rows take tens of times longer (file writes are slower, and Windows Defender scans new files), so a local run prints its rows but its verdict means nothing there.

## Earlier measurements (history)

Until 1.4.0 the gate ran the Python 0.8.0 program beside this binary and failed unless Rust was faster on every row. That comparison was removed in 1.4.1 with the rest of the Python program. The tables below are the last ones it produced, measured on 5 November 2026 on a Windows 11 desktop (x86-64) with CPython 3.12.10 and `mcp` 1.30.0, median of 3 runs, in seconds, while another build job was running.

| Operation | Python seconds | Rust seconds |
| --- | ---: | ---: |
| startup and status | 1.7481 | 0.0102 |
| status x450 after 450 agents | 1.0599 | 0.2301 |
| register x100 | 2.2121 | 0.0945 |
| lock x100 | 1.8191 | 0.1246 |
| get_agent_tree x20 after 100 agents | 3.2875 | 0.2107 |

### Review workload (history)

The workload the fourth and fifth reviews used: one server, 450 agents, then each row in turn.

| Operation | Python seconds | Rust seconds |
| --- | ---: | ---: |
| startup and first call | 2.8033 | 0.0690 |
| register x450 | 13.6019 | 1.1126 |
| lock acquire and release x450 | 13.0083 | 3.8100 |
| contended lock x450 | 8.1265 | 3.0034 |
| notify_change x450 | 5.0373 | 3.4760 |
| get_notifications x150 | 1.4648 | 0.3940 |
| send_message x450 | 4.6299 | 3.3844 |
| create_task x450 | 4.7562 | 3.4792 |
| query_tasks x150 | 4.3110 | 1.1900 |
| status x450 | 2.0919 | 0.6314 |
| get_agent_tree x150 | 9.1026 | 1.6958 |

Rust was faster on every row of both tables. On Linux the fifth review measured the same workload with Rust ahead on every row as well (writes about 1 ms each); Windows file operations make every write slower on both sides.

## Reply size (1.1.0)

`cargo test --release --test multi_agent -- --nocapture` prints the reply bytes of its 39 calls (a planner and two workers on one store). Measured on the same Windows machine on 5 November 2026:

| Build | Reply text bytes, 39 calls | `tools/list` bytes, all groups |
| --- | ---: | ---: |
| 1.0.0 (indented JSON, `\uXXXX` escapes) | 9,934 | 36,593 |
| 1.1.0 (compact JSON, UTF-8 text) | about 7,605 | 38,146 |

Replies are 23% smaller. `tools/list` is sent once per session and grew by the three handoff tool schemas; the lean set in the README is 18.9 KB.

Do not copy these numbers onto another machine and call them current. Re-run the commands.
