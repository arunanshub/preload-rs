# 0010. Know which app a process is, inside a sandbox or an interpreter

Date: 2026-12-19
Status: Accepted
Pull request: #330

## The problem

preload names an app by the path of its executable, and learns which files
it maps by their paths. Two kinds of apps break this on today's desktops.

**Sandboxed apps.** Flatpak and snap run each app in a mount namespace of its
own: a private view of the file tree. Inside a Flatpak, `/usr` is the
runtime the app ships with, and `/app` is the app itself. `/proc/<pid>/exe`
and `/proc/<pid>/maps` give paths as the app sees them, but preload opens
files as it sees them itself. We checked this with a process in a namespace
of its own (`unshare -m`) that had a directory bound at `/app`: its maps
listed `/app/bin/...`, a path that does not exist for preload. preload then
did one of two wrong things:

- dropped the app, because `/app/...` matched no allowed prefix or did not
  exist, or
- prefetched the host's own `/usr/lib/libgtk-4.so.1` for a Flatpak that
  maps its runtime's `/usr/lib/libgtk-4.so.1`, a different file.

**Interpreted apps.** Meld, many GNOME tools and lots of small utilities are
Python scripts. Others run on Node, Perl, Ruby, Java or GJS. They all share
one executable, such as `/usr/bin/python3.12`. preload saw one "app" that
starts all the time and maps a mix of every script's files, so it could not
tell you were about to open Meld rather than run some other Python tool.

## What we decided

- **Translate a sandboxed path to the path preload sees.** For a process in
  another mount namespace, preload reads the process's mount table
  (`/proc/<pid>/mountinfo`) and its own. The process's table says which
  filesystem, and which directory in it, the path is on. Any of preload's own
  mounts of that filesystem that covers the same directory gives a path for
  the same file. For a Flatpak this turns `/usr/lib/libgtk-4.so.1` into
  `/var/lib/flatpak/runtime/org.gnome.Platform/.../files/lib/libgtk-4.so.1`.
- **Check every translated path before using it.** preload compares the file
  at the translated path with the file the process sees at its own path
  (through `/proc/<pid>/root`), by device and inode number from `stat`. A
  path is used only if both are the same file. If no candidate passes,
  preload leaves that file out, or the whole process if it is the
  executable.
- **Name an interpreter's process by its script.** When the executable's
  file name is on `system.interpreters` (default: `python`, `perl`, `ruby`,
  `node`, `nodejs`, `java`, `gjs-console`, `electron`, each also with a
  version such as `python3.12`), preload takes the first argument that is
  not an option. It resolves it from the process's working directory and
  uses it as the app's name if it is an existing regular file. `python3
  /usr/bin/meld` becomes the app `/usr/bin/meld`. `python3 -m http.server`
  and `python3 -c ...` keep the interpreter's name.
- **Allow Flatpak's system install by default.** `/var/lib/flatpak/` joins
  the default `mapprefix` and `exeprefix`. Per-user installs live under each
  home directory, so `GUIDE.md` shows how to add them.
- **Do nothing new for processes in preload's own namespace.** One
  `readlink` of `/proc/<pid>/ns/mnt` per process tells them apart. Mount
  tables are read only for other namespaces, once per namespace per scan,
  and each path is looked up once per scan.

## Consequences

- Flatpak and snap apps are learned and prefetched. We verified the whole
  path once as root, in a real namespace: an interpreter ran a script from
  the bound `/app` and mapped a data file there. preload named the app by the
  script's host path and listed the data file and the interpreter at their
  host paths, with no `/app` path left. A file that existed only inside the
  namespace, on a tmpfs mounted over a host directory, was left out.
- CI cannot create namespaces without root, so tests cover the translation
  rules on mount tables (a Flatpak, a snap, mounts that hide others, a file
  bound on its own) and a property test: put a file somewhere in a
  filesystem, mount parts of it in a namespace and on the host, and the
  namespace's path must lead back to the host's path. The lookup and its
  `stat` check run against preload's own process, and a real Python process
  tests the interpreter naming.
- A Flatpak's path holds the hash of the installed commit. After an update
  the app has a new path, and preload learns it as a new app; the old one
  fades out with the model's half-life.
- Each system service with a private `/tmp` or a read-only `/usr`
  (`PrivateTmp=`, `ProtectSystem=`) runs in a namespace of its own. preload
  reads and parses one mount table for each such namespace per scan, and
  `stat`s each of its paths twice. We have not measured this on a busy
  server.
- A file that only exists inside a sandbox, such as a tmpfs or a container
  image that preload cannot see, is left out. A container's files are in
  scope only where preload's own mounts show them.
- A translation that fails is silent apart from a `trace` log line, like
  other files preload skips.

### Security

preload already runs as root and reads every process's `/proc` entries.
This adds reads of `mountinfo`, `cmdline`, `cwd` and `/proc/<pid>/root`,
which need the same access.

A process controls its own mount table and arguments, so preload trusts
neither. A translated path is used only if `stat` shows it is the very file
the process maps, so a crafted namespace cannot make preload read a file it
would not read anyway. A script path is only a name: preload checks that it
exists and passes it through the same admission prefixes as any executable,
but prefetches only the files the process maps. Mount paths with spaces are
escaped in `mountinfo` (`\040`), and the procfs crate does not unescape them;
the `stat` check rejects such a path rather than using a wrong one.

## Other options

- **Name apps by their systemd scope.** Desktops start each app in a scope
  such as `app-flatpak-org.gnome.Maps-1234.scope`, which names the app
  without a path. That would survive Flatpak updates. We left it out: it
  needs a second kind of app identity next to paths in the model, the
  database and the trace format, it only works on systemd desktops that
  launch apps this way, and it would not tell preload which files to load.
  Path translation is needed either way. We can add it later as a name for
  apps that translation already finds.
- **Compare with the device number in `/proc/<pid>/maps`.** It would save one
  `stat` per path. On btrfs, `maps` and `stat` can report different device
  numbers for the same file, so we compare `stat` with `stat`.
- **Use translated paths without checking them.** Mounts over mounts can hide
  a directory, so the first candidate can be a different file. A wrong guess
  would prefetch the wrong file and teach the model a wrong app.
- **Read files through `/proc/<pid>/root` instead of translating.** That path
  only works while the process runs, and preload prefetches apps before they
  start.
