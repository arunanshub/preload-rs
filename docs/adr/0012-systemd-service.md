# 0012. Ship a systemd unit that does not starve preload

Date: 2026-12-19
Status: Accepted
Pull request: #333

## The problem

preload runs as a daemon from boot, so most people run it as a systemd
service. We shipped no unit, so each user or distribution wrote their own.
Two habits from writing units for other services quietly break preload:

- **A memory limit** (`MemoryMax=`, `MemoryHigh=`). Linux charges a page of
  file cache to the control group of the process that read it in, and the
  cgroup v2 documentation says it stays charged there until it is freed.
  preload reads files for other apps, so the cache it fills counts against
  preload's own service. We measured this. A process in a memory cgroup asked
  the kernel to read a 1 GiB file ahead, the way preload does: in 128 KiB
  `posix_fadvise(WILLNEED)` calls. Then we counted the cached pages with
  `mincore`.

  | Limit | Cached afterwards | Charged to the cgroup |
  |---|---:|---:|
  | none | 1024 MiB | |
  | 2 GiB | 1024 MiB | 1024 MiB |
  | 512 MiB | 510 MiB | 510 MiB |
  | 128 MiB | 127 MiB | 127 MiB |

  Two runs gave the same numbers. This machine has cgroup v1's memory
  controller, which charges page cache the same way. With a limit, preload
  evicts its own prefetches to stay under it.

- **Sandboxing that gives the service a private view.** `ProtectSystem=`,
  `ProtectHome=`, `PrivateTmp=`, `PrivateDevices=`, `ProtectKernelTunables=`,
  `ProtectKernelModules=`, `ProtectKernelLogs=`, `ProtectControlGroups=`,
  `ProtectHostname=`, `ProtectProc=` and `ProcSubset=` all go through
  systemd's `setup_namespace()`, which gives the service a mount namespace
  of its own. preload then sees every process as one in another namespace
  (ADR 0010) and translates every path. `ProtectHome=` also hides `/home`,
  so preload drops the files apps there use, and `ProtectProc=invisible`
  hides other users' processes.

We also found that preload ignored SIGTERM. systemd stops a service, and the
system shuts down, with SIGTERM, so preload died without saving and lost up
to an hour of learning (the default autosave interval).

Running preload under the unit's limits showed two more bugs in its main
loop. It slept out the whole cycle (20 seconds by default) before it looked
at signals, so a SIGTERM sent 5 seconds after a scan took effect 15 seconds
later, and `systemctl stop` waited that long. And a signal such as SIGUSR2
(save now) that arrived during a scan cancelled that scan.

## What we decided

- **Ship `dist/systemd/preload-rs.service`** in each release archive, with
  install steps in `GUIDE.md`. It runs `preload-rs --state
  /var/lib/preload-rs/state.db`, with `StateDirectory=` creating that
  directory, owner-only.
- **No memory limit, and no setting that creates a mount namespace.** The
  unit says why in comments, so no one adds them back as routine hardening.
  `[model.memory]` already bounds how much preload reads.
- **Keep only the capabilities preload uses.** We ran each operation preload
  performs against a process of user `nobody` running from a private
  directory, with different capability bounding sets:
  - `CAP_SYS_PTRACE` reads its `/proc/<pid>/exe`, `maps`, `cwd` and
    `ns/mnt`.
  - `CAP_DAC_READ_SEARCH` reads its `pagemap` (mode 0400), looks through
    `/proc/<pid>/root`, and opens files in private directories.
  - `CAP_FOWNER` opens files preload does not own with `O_NOATIME`.

  With all three, a full preload run learned that process and its 5 maps.
  Without `CAP_SYS_PTRACE`, it learned nothing of it.
- **Block the system calls preload never makes.** We traced a daemon run
  (scans, reload, status dump, save, shutdown) and the prefetch and hit-rate
  tests with `strace`. None of the calls in `@clock`, `@cpu-emulation`,
  `@debug`, `@module`, `@mount`, `@obsolete`, `@raw-io`, `@reboot` or
  `@swap` appeared, so the unit denies those groups. A denied call returns
  `EPERM` instead of killing the daemon. Calls outside these groups stay
  allowed, so a newer call such as `cachestat` keeps working on a
  systemd that does not know its name.
- **Add the settings that need no namespace**: `NoNewPrivileges=`,
  `RestrictAddressFamilies=AF_UNIX`, `IPAddressDeny=any`,
  `RestrictNamespaces=`, `RestrictRealtime=`, `RestrictSUIDSGID=`,
  `LockPersonality=`, `MemoryDenyWriteExecute=`,
  `SystemCallArchitectures=native` and `UMask=0077`.
- **Run at the lowest priority**: `Nice=19` and `IOSchedulingClass=idle`.
  Prefetching is background work. The kernel's I/O priority documentation
  says the idle class gets disk time "only... when no one else needs the
  disk", and that I/O priorities work with the BFQ and mq-deadline
  schedulers.
- **Stop cleanly on SIGTERM**, as on SIGINT: preload saves its state when
  `save_on_shutdown` is set, then exits with status 0.
- **Act on signals while waiting for the next scan.** The main loop now
  waits for the next scan, a shutdown and a control signal at once. A
  control signal is handled right away and does not move the next scan
  earlier. During a scan, only a shutdown interrupts it; other signals wait
  until the scan ends.

## Consequences

- `systemd-analyze verify` accepts the unit. `systemd-analyze security`
  rates its exposure 3.7 ("OK") out of 10. Without the seccomp and umask
  settings it was 5.3. Most of the rest is the namespace sandboxing we
  leave out on purpose.
- We could not run the unit under systemd here: our test machine's PID 1 is
  not systemd. We checked each part on its own instead: the capabilities
  with `setpriv`, the system calls with `strace`, and the syntax with
  `systemd-analyze`.
- The three capabilities are as good as root against an attacker who has
  taken over preload: `CAP_SYS_PTRACE` allows writing another process's
  memory through `/proc/<pid>/mem`, and no capability gives read-only access
  to other processes. The restrictions guard against mistakes and simple
  exploits, not a determined attacker. Nothing preload runs needs more.
- We did not measure the I/O priority. This machine's disk is served from
  the host's cache, so reads never compete. On a disk with the `none`
  scheduler, common for NVMe, the kernel's documentation does not list
  I/O priorities as supported, and paced prefetch (ADR 0006) is what keeps
  preload gentle. Under constant disk load, idle-class reads can wait a
  long time; preload only prefetches less then.
- The unit starts `/usr/local/bin/preload-rs`, where `GUIDE.md` installs
  the binary from a release archive. A distribution package changes the
  path.

## Other options

- **A high memory limit, as a safety net.** Any limit below what preload
  prefetches evicts its own work, and the limit would have to cover the
  whole budget anyway. The memory budget in the config is the right knob.
- **A dedicated user with ambient capabilities** instead of root. The
  capabilities would be the same three, and they are root-equivalent, so it
  buys little. It also needs a system user created at install time.
- **Ask for read-only `/proc` access instead.** Linux has no capability
  that grants `PTRACE_MODE_READ` without also granting attach.
- **`ProtectClock=` and `PrivateNetwork=`.** The seccomp filter already
  denies setting the clock, and `IPAddressDeny=any` with
  `RestrictAddressFamilies=AF_UNIX` already cuts off the network, without
  the side effects on devices and mounts.
