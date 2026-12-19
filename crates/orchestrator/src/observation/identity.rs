#![forbid(unsafe_code)]

//! Which file, and which app, a process is.
//!
//! A process in a mount namespace of its own, as Flatpak and snap apps run,
//! can see a different file at the same path: its `/usr` is its runtime's,
//! not the host's. `/proc/<pid>/exe` and `/proc/<pid>/maps` give paths as
//! the process sees them, but preload opens files as it sees them itself.
//! [`translated_paths`] finds where preload sees the same file.
//!
//! An interpreter such as `python3` runs many apps from one executable.
//! [`script_argument`] finds the script it runs, so each app gets a name of
//! its own.

use std::path::{Component, Path, PathBuf};

/// One line of `/proc/<pid>/mountinfo`: a directory of a filesystem, and
/// where it appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// The filesystem's device, as `major:minor`.
    pub device: String,
    /// The directory of the filesystem that is mounted, from its top.
    pub root: PathBuf,
    /// Where it appears.
    pub mount_point: PathBuf,
}

impl From<procfs::process::MountInfo> for Mount {
    fn from(info: procfs::process::MountInfo) -> Self {
        Self {
            device: info.majmin,
            root: info.root.into(),
            mount_point: info.mount_point,
        }
    }
}

/// Where `outer` may see the file that a process with `inner` mounts calls
/// `path`, best guess first.
///
/// The file is on the filesystem of the `inner` mount that holds `path`. Any
/// `outer` mount of the same filesystem whose directory contains the file
/// shows it. A later mount can hide part of an earlier one, so a caller must
/// check that each path is the same file before it uses one.
pub fn translated_paths<'a>(
    path: &Path,
    inner: &[Mount],
    outer: &'a [Mount],
) -> impl Iterator<Item = PathBuf> + 'a {
    // The mount that holds the path has the longest mount point above it. Of
    // two on the same point, the later one hides the earlier.
    let in_filesystem = inner
        .iter()
        .filter_map(|mount| {
            let rest = path.strip_prefix(&mount.mount_point).ok()?;
            Some((mount, join(&mount.root, rest)))
        })
        .max_by_key(|(mount, _)| mount.mount_point.components().count())
        .map(|(mount, file)| (mount.device.clone(), file));

    outer.iter().filter_map(move |mount| {
        let (device, file) = in_filesystem.as_ref()?;
        if mount.device != *device {
            return None;
        }
        let rest = file.strip_prefix(&mount.root).ok()?;
        Some(join(&mount.mount_point, rest))
    })
}

/// `base` joined with `rest`, without the trailing slash `Path::join` adds
/// for an empty `rest`, which would make a file's path fail to open.
fn join(base: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rest)
    }
}

/// Whether `exe` is one of the interpreters `names`: its file name is a name
/// on the list, or one followed by a version, as in `python3.12`.
pub fn is_interpreter(exe: &Path, names: &[String]) -> bool {
    let Some(file_name) = exe.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    names.iter().any(|name| {
        file_name
            .strip_prefix(name.as_str())
            .is_some_and(|version| {
                version.is_empty()
                    || (version.starts_with(|c: char| c.is_ascii_digit())
                        && version.chars().all(|c| c.is_ascii_digit() || c == '.'))
            })
    })
}

/// The script an interpreter was started with, as an absolute path: its
/// first argument that is not an option, taken from `cwd` if relative.
/// `args` excludes the interpreter itself.
///
/// This is a guess the caller must check: in `python3 -m http.server` or
/// `python3 -X dev app.py` that argument is not a file, and the process
/// keeps the interpreter's name.
pub fn script_argument(args: &[String], cwd: &Path) -> Option<PathBuf> {
    let arg = args.iter().find(|arg| !arg.starts_with('-'))?;
    let path = cwd.join(arg);
    // Drop the `.` of `./app.py`, so the same script gets the same name.
    Some(
        path.components()
            .filter(|component| *component != Component::CurDir)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(device: &str, root: &str, mount_point: &str) -> Mount {
        Mount {
            device: device.into(),
            root: root.into(),
            mount_point: mount_point.into(),
        }
    }

    fn translated(path: &str, inner: &[Mount], outer: &[Mount]) -> Vec<PathBuf> {
        translated_paths(Path::new(path), inner, outer).collect()
    }

    /// The host as preload sees it: one root filesystem, and a snap's
    /// squashfs at its revision directory.
    fn host() -> Vec<Mount> {
        vec![
            mount("254:0", "/", "/"),
            mount("0:22", "/", "/proc"),
            mount("7:3", "/", "/snap/core22/1564"),
        ]
    }

    // Flatpak binds the app's and the runtime's `files` directories at
    // `/app` and `/usr`. Without translation preload would prefetch the
    // host's own `/usr/lib/libgtk-4.so.1`, a different file, or nothing.
    #[test]
    fn a_flatpak_path_becomes_the_path_of_its_install() {
        let runtime = "/var/lib/flatpak/runtime/org.gnome.Platform/x86_64/47/abc/files";
        let app = "/var/lib/flatpak/app/org.gnome.Maps/x86_64/stable/def/files";
        let flatpak = vec![
            mount("0:40", "/", "/"),
            mount("254:0", runtime, "/usr"),
            mount("254:0", app, "/app"),
        ];

        assert_eq!(
            translated("/usr/lib/libgtk-4.so.1", &flatpak, &host()),
            [PathBuf::from(format!("{runtime}/lib/libgtk-4.so.1"))]
        );
        assert_eq!(
            translated("/app/bin/gnome-maps", &flatpak, &host()),
            [PathBuf::from(format!("{app}/bin/gnome-maps"))]
        );
        // The sandbox's own tmpfs root is not visible from the host.
        assert!(translated("/etc/passwd", &flatpak, &host()).is_empty());
    }

    // A snap sees its base snap as `/`, and the host sees it under /snap.
    #[test]
    fn a_snap_path_becomes_a_path_under_its_base() {
        let snap = vec![mount("7:3", "/", "/"), mount("0:22", "/", "/proc")];
        assert_eq!(
            translated("/usr/lib/libc.so.6", &snap, &host()),
            [PathBuf::from("/snap/core22/1564/usr/lib/libc.so.6")]
        );
    }

    // A mount over a directory hides what was there: the file a process
    // means is on the later of two mounts at the same point, and on the
    // deepest mount above the path.
    #[test]
    fn the_file_is_on_the_mount_that_hides_the_others() {
        let inner = vec![
            mount("254:0", "/", "/"),
            mount("254:0", "/srv/old", "/data"),
            mount("254:0", "/srv/new", "/data"),
            mount("254:0", "/srv/deep", "/data/sub"),
        ];
        assert_eq!(
            translated("/data/x", &inner, &host()),
            [PathBuf::from("/srv/new/x")]
        );
        assert_eq!(
            translated("/data/sub/y", &inner, &host()),
            [PathBuf::from("/srv/deep/y")]
        );
        // `/database` is not under the `/data` mount.
        assert_eq!(
            translated("/database", &inner, &host()),
            [PathBuf::from("/database")]
        );
    }

    // Flatpak also binds single files, such as /etc/resolv.conf. Their path
    // must not gain a trailing slash, which would fail to open.
    #[test]
    fn a_file_mounted_on_its_own_keeps_its_path() {
        let inner = vec![mount("254:0", "/run/resolv.conf", "/etc/resolv.conf")];
        assert_eq!(
            translated("/etc/resolv.conf", &inner, &host()),
            [PathBuf::from("/run/resolv.conf")]
        );
    }

    // When the host mounts the same filesystem twice, either path shows the
    // file, unless a later mount hides one; the caller checks each in turn.
    #[test]
    fn every_host_mount_of_the_filesystem_is_a_candidate() {
        let outer = vec![mount("254:0", "/", "/"), mount("254:0", "/home", "/home2")];
        let inner = vec![mount("254:0", "/home/ana", "/home/ana")];
        assert_eq!(
            translated("/home/ana/app.py", &inner, &outer),
            [
                PathBuf::from("/home/ana/app.py"),
                PathBuf::from("/home2/ana/app.py")
            ]
        );
    }

    #[test]
    fn interpreters_match_by_name_and_version() {
        let names = ["python".to_owned(), "node".to_owned()];
        for exe in [
            "/usr/bin/python",
            "/usr/bin/python3",
            "/usr/bin/python3.12",
            "/opt/node",
        ] {
            assert!(is_interpreter(Path::new(exe), &names), "{exe}");
        }
        for exe in [
            "/usr/bin/pythonista",
            "/usr/bin/python3-config",
            "/usr/bin/nodejs",
            "/",
        ] {
            assert!(!is_interpreter(Path::new(exe), &names), "{exe}");
        }
    }

    #[test]
    fn the_script_is_the_first_argument_that_is_not_an_option() {
        let args = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let cwd = Path::new("/home/ana");
        assert_eq!(
            script_argument(&args(&["-u", "/usr/bin/meld", "a.txt"]), cwd),
            Some("/usr/bin/meld".into())
        );
        assert_eq!(
            script_argument(&args(&["./tools/app.py"]), cwd),
            Some("/home/ana/tools/app.py".into()),
            "a relative script is found from the working directory"
        );
        assert_eq!(
            script_argument(&args(&["-m", "http.server"]), cwd),
            Some("/home/ana/http.server".into()),
            "a module name is a guess the caller must check"
        );
        assert_eq!(script_argument(&args(&["-i"]), cwd), None);
    }

    mod properties {
        use super::*;
        use proptest::collection::vec;
        use proptest::prelude::*;

        fn segments(len: std::ops::Range<usize>) -> impl Strategy<Value = Vec<String>> {
            vec("[a-z]{1,4}", len)
        }

        fn absolute(segments: &[String]) -> PathBuf {
            std::iter::once("/")
                .chain(segments.iter().map(String::as_str))
                .collect()
        }

        proptest! {
            // Build the answer first: a file at a known place in a
            // filesystem, a namespace that mounts part of it somewhere, and
            // a host that mounts part of it elsewhere. The namespace's path
            // must lead back to the host's path for the same file, past the
            // mounts of other filesystems on both sides.
            #[test]
            fn a_namespace_path_leads_back_to_the_host_path_of_the_file(
                file in segments(1..6),
                inner_depth in 0usize..6,
                outer_depth in 0usize..6,
                inner_point in segments(0..3),
                outer_point in segments(0..3),
                other_points in vec(segments(0..3), 0..4),
            ) {
                let inner_depth = inner_depth.min(file.len());
                let outer_depth = outer_depth.min(file.len());
                let mut inner = vec![
                    // The sandbox's own root, as Flatpak's tmpfs.
                    mount("0:40", "/", "/"),
                    Mount {
                        device: "254:0".into(),
                        root: absolute(&file[..inner_depth]),
                        mount_point: absolute(&inner_point),
                    },
                ];
                // Another directory of the same filesystem, mounted where the
                // namespace cannot see it at this path: above the mount
                // point, or on the same point but hidden under the later one.
                let decoy = "/decoy0";
                match inner_point.split_last() {
                    Some((_, parent)) => inner.push(mount("254:0", decoy, absolute(parent).to_str().unwrap())),
                    None => inner.insert(1, mount("254:0", decoy, "/")),
                }
                let mut outer: Vec<Mount> = other_points
                    .iter()
                    .map(|point| Mount {
                        device: "0:22".into(),
                        root: "/".into(),
                        mount_point: absolute(point),
                    })
                    .collect();
                outer.push(Mount {
                    device: "254:0".into(),
                    root: absolute(&file[..outer_depth]),
                    mount_point: absolute(&outer_point),
                });
                let seen_inside: PathBuf = absolute(&inner_point).join(file[inner_depth..].join("/"));
                let seen_outside: PathBuf = absolute(&outer_point).join(file[outer_depth..].join("/"));

                let found: Vec<PathBuf> = translated_paths(&seen_inside, &inner, &outer).collect();

                prop_assert_eq!(found, vec![seen_outside], "inside: {}", seen_inside.display());
            }

            // cmdline is written by the process, so any text can arrive.
            // The guess must never panic and must give an absolute path
            // without `.` parts, or nothing when every argument is an option.
            #[test]
            fn the_script_guess_is_absolute_for_any_arguments(
                args in vec(any::<String>(), 0..5),
                cwd in segments(0..4),
            ) {
                let guess = script_argument(&args, &absolute(&cwd));

                prop_assert_eq!(guess.is_none(), args.iter().all(|arg| arg.starts_with('-')));
                if let Some(path) = guess {
                    prop_assert!(path.is_absolute(), "{}", path.display());
                    prop_assert!(
                        !path.components().any(|part| part == Component::CurDir),
                        "{}", path.display()
                    );
                }
            }

            // A name on the list with a version after it is the same
            // interpreter; any other suffix is a different program.
            #[test]
            fn only_a_version_may_follow_an_interpreter_name(
                dir in segments(0..3),
                name in "[a-z]{1,8}",
                version in "[0-9][0-9.]{0,5}",
                other in "[a-z._-][a-z0-9._-]{0,5}|[0-9][0-9.]{0,3}[a-z_-][a-z0-9._-]{0,3}",
            ) {
                let names = [name.clone()];
                let dir = absolute(&dir);
                let versioned = dir.join(format!("{name}{version}"));
                let different = dir.join(format!("{name}{other}"));
                prop_assert!(is_interpreter(&dir.join(&name), &names));
                prop_assert!(is_interpreter(&versioned, &names), "{}", versioned.display());
                prop_assert!(!is_interpreter(&different, &names), "{}", different.display());
            }
        }
    }
}
