//! A pass's bound holds the pass's own process and nothing of the run's
//! (`bound::Bound::pass`): a pairing whose own process holds a hundred
//! megabytes of ballast (`run::PARENT_BALLAST`) records each pass's group
//! at its start (`run::AUDIT_WORKLOAD`) under the few megabytes a pass in
//! a group of its own begins with, and above nothing, which is the record
//! that the pass ran in its group at all. Where this host has no cgroup v1
//! memory controller to write -- cgroup v2 alone, the hosted runners --
//! the test says so and checks nothing, since a v2 group is bounded by
//! whoever starts the run; the v2 layouts are held by `bound`'s own tests.

use std::process::Command;

/// One run under a bound at a time on a machine, which a second is refused for.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn v1_memory_controller() -> bool {
    std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|t| {
        t.lines().any(|l| {
            l.split(':')
                .nth(1)
                .is_some_and(|c| c.split(',').any(|c| c == "memory"))
        })
    })
}

/// A pass that something other than its limit kills is no result: the pairing
/// fails, and names no kill under the bound.
#[test]
fn a_kill_the_limit_did_not_make_is_no_kill_of_the_bounds() {
    use std::os::unix::fs::PermissionsExt as _;
    if !v1_memory_controller() {
        eprintln!("no cgroup v1 memory controller here; no pass is killed under one");
        return;
    }
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!("supdb-next-otherkill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    // In the pass's place, a process that dies of SIGKILL by its own hand.
    let dies = tmp.join("dies");
    std::fs::write(&dies, "#!/bin/sh\nkill -9 $$\n").unwrap();
    std::fs::set_permissions(&dies, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args("ab --arms supdb,supdb --size 20000 --reps 1 --passes load --bound".split(' '))
        .arg((256u64 << 20).to_string())
        .env("TMPDIR", &tmp)
        .env("SUPDB_PASS_WRAP", &dies)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("failed in a process of its own (signal: 9"),
        "{stderr}"
    );
    assert!(!out.status.success() && out.status.code() != Some(137));
    let _ = std::fs::remove_dir_all(&tmp);
}

/// So with a run of `bench long` and with a memory pass, whose processes are
/// killed from outside under a limit they are far from.
#[test]
fn a_kill_from_outside_is_no_kill_of_the_limits() {
    if !v1_memory_controller() {
        eprintln!("no cgroup v1 memory controller here; no process is killed under a limit");
        return;
    }
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let long = "long --arms supdb --size 1000000 --secs 1 --runs 1 --workloads updates-uniform";
    let ab = "ab --arms supdb,supdb --size 100000 --reps 1 --passes load,memory";
    for (args, child, said) in [
        (long, "long-pass", "updates-uniform failed (signal: 9"),
        (ab, "memory-pass", "at 100000 keys failed (signal: 9"),
    ] {
        let tmp = std::env::temp_dir().join(format!("supdb-next-{child}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let err = tmp.join("err");
        let mut run = Command::new(env!("CARGO_BIN_EXE_bench"))
            .args(args.split(' '))
            .args(["--bound", &(1u64 << 30).to_string()])
            .current_dir(&tmp)
            .env("TMPDIR", &tmp)
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(&err).unwrap())
            .spawn()
            .unwrap();
        // The run's own child, by its command and its spec under `tmp`.
        let of = |pid: &str| {
            let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let mut args = line.split(|b| *b == 0).skip(1);
            args.next() == Some(child.as_bytes())
                && (args.next()).is_some_and(|s| s.starts_with(tmp.to_str().unwrap().as_bytes()))
        };
        let status = loop {
            let pids = std::fs::read_dir("/proc").unwrap().flatten();
            let pids = pids.filter_map(|p| p.file_name().into_string().ok());
            if let Some(pid) = pids.filter(|p| p.parse::<u32>().is_ok()).find(|p| of(p)) {
                Command::new("kill").args(["-9", &pid]).status().unwrap();
                break run.wait().unwrap();
            }
            if let Some(status) = run.try_wait().unwrap() {
                break status;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        let err = std::fs::read_to_string(&err).unwrap();
        assert!(err.contains(said), "{child}: {err}");
        assert!(!status.success() && status.code() != Some(137), "{err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[test]
fn a_pass_bound_sees_nothing_the_run_holds() {
    if !v1_memory_controller() {
        eprintln!("no cgroup v1 memory controller here; the per-pass bound is not exercised");
        return;
    }
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!("supdb-next-boundiso-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let ballast = 100u64 << 20;
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args([
            "ab",
            "--arms",
            "supdb,supdb",
            "--size",
            "20000",
            "--reps",
            "1",
            "--passes",
            "load",
            "--bound",
            &(256u64 << 20).to_string(),
        ])
        .env("TMPDIR", &tmp)
        .env("SUPDB_BENCH_PARENT_BALLAST", ballast.to_string())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "bench ab: {}\n{stdout}\n{stderr}",
        out.status
    );
    assert!(
        stderr.contains("each pass in a group of its own"),
        "the pairing bounded each pass on its own: {stderr}"
    );
    let line = stdout
        .lines()
        .find(|l| l.starts_with("bound-start group_bytes"))
        .unwrap_or_else(|| panic!("no audit line in the table:\n{stdout}"));
    let f: Vec<f64> = line
        .split_whitespace()
        .skip(2)
        .take(2)
        .map(|x| x.parse().unwrap())
        .collect();
    for b in &f {
        assert!(
            *b > 0.0 && *b < (32u64 << 20) as f64,
            "a pass began with {b} bytes charged to its bound, with {ballast} held by the run: {line}"
        );
    }
    // The room the groups above the passes' left them is recorded beside
    // it wherever one above is limited (`bound::room_above_at`, read here
    // from this process's own group, under which the pairing made its
    // own), and a pass that began with less of it than its bound is
    // reported, as the gate's own run of this test is where the builds
    // before it have filled the group above.
    let own = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|t| supdb_bench::bound::parse_cgroup_path(&t))
        .map(|g| std::path::Path::new("/sys/fs/cgroup/memory").join(g.trim_start_matches('/')));
    let limited = own
        .as_ref()
        .is_some_and(|g| supdb_bench::bound::room_above_at(&g.join("pass"), false).is_some());
    let room = stdout
        .lines()
        .find(|l| l.starts_with("bound-start room_above_bytes"));
    assert_eq!(
        room.is_some(),
        limited,
        "the room above is recorded where a group above is limited ({limited}):\n{stdout}"
    );
    if let Some(line) = room {
        let f: Vec<f64> = line
            .split_whitespace()
            .skip(2)
            .take(2)
            .map(|x| x.parse().unwrap())
            .collect();
        let short = f.iter().any(|b| *b < (256u64 << 20) as f64);
        assert_eq!(
            stderr.contains("of room in the groups above its own"),
            short,
            "a pass short of room above its bound is reported, and no other: {line}\n{stderr}"
        );
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
