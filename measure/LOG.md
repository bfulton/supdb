# Measurement log at 87b88c05

The commit under measurement is `87b88c05` (the head of
`claude/supdb-pretag-coordination-4qj5t4` when read, 2026-11-30T13:57Z). The
freeze it is read against is C0 = `b3a043dc`, whose rows and floor are on
`release-measure` under `measure/` (its `LOG.md` is the model for this one).
Runs are from a detached worktree of `87b88c05` at `/home/user/m87` (nothing
tracked changed; `git status --porcelain --untracked-files=no` empty); rows,
logs and each run's TMPDIR under `/home/user/base`. Times are UTC.

Host class (`bench machine`): `x86_64/intel-r-xeon-r-processor-2.30ghz/4c/16g/hypervisor`,
kernel 6.18.44-fc-v880, 16,473,316 kB; cgroup v1 memory mount, the shell's
group limited at 14,338,371,584 bytes, hierarchical; `/dev/vda` ext4, no swap.
C0's rows of this class are the quick numbered row `20261128T110128Z`, the
two full rows and the floor; its encrypted row and its three bounded rows are
of the 2.10GHz class, and it has no quick row of ids and no bounded row of
ids under 1 GiB.

Binary stamp (`bench stamp`): `87b88c05a585e57133ad2f6479e40dce61395217`, no
`-dirty`, rustc 1.100.0. Built with `cd bench && cargo build --release --bin bench`
(cargo reported 7m 24s).

The environment of this container carries two variables the run sheet's
check (`env | grep -E '^(SUPDB_|...)'` must print nothing) trips on,
`SUPDB_AWS_ACCESS_KEY` and `SUPDB_AWS_SECRET_KEY`, set by the environment's
configuration. Nothing in the tree reads either name. Every command below
ran with both unset (`unset` in the run's shell), and the check printed
nothing in that shell.

Reading a row: `python3 -I measure/tools/cmp.py ROW [--c0 C0ROW --floor PAIRS NAME]`
(its header says what each list is). The cells pull request #49 stepped
are named and not compared: every mix of both families (`ycsb-*`,
`ycsbs-*`, the read-through before each), `read-cold` (new) and the load's
`device_bytes_per_byte` (read at the device).

## 0. Set-up and smokes

- `sh scripts/deps.sh`: `all deps ready: rust node libclang faster`; FASTER
  fetched at the pin (PIN = COMMIT = 332ea7da).
- `sh scripts/ooc.sh --prove-red`, 2026-11-30T14:06:29Z:
  `ooc.sh: the gate fired on a bound of 67108864 bytes (exit 1), as it must`
  (`measure/logs/smoke-red.out`).
- `./target/release/bench run --scale quick --top 10000 --bottom 10000 --reps 1 --out /home/user/base/smoke`,
  2026-11-30T14:06:29Z to 14:07:22Z: every arm opened once, row
  `measure/smoke-quick-20261130T140630Z-87b88c0.json` (a smoke, not a row
  of the series).

Rows are kept at the run sheet's `$BASE/rows/...` paths (`BASE=/home/user/base`)
and copied here under `measure/rows/` at the same relative path.
