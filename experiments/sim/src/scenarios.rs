//! Scenario definitions. To add a scenario: write a fn returning `Scenario`
//! and register it in `by_name`.

use crate::workload::*;

pub fn by_name(name: &str, days: u32) -> Option<Scenario> {
    match name {
        "desktop" => Some(desktop(days)),
        "habit-shift" => Some(habit_shift(days)),
        "no-noise" => Some(no_noise(days)),
        _ => None,
    }
}

pub const NAMES: &[&str] = &["desktop", "habit-shift", "no-noise"];

fn tiers() -> Vec<TierSpec> {
    let l = "/usr/lib/x86_64-linux-gnu";
    vec![
        tier(
            "base",
            &[
                (&format!("{l}/libc.so.6"), 2.0),
                (&format!("{l}/ld-linux-x86-64.so.2"), 0.25),
                (&format!("{l}/libm.so.6"), 0.9),
                (&format!("{l}/libstdc++.so.6"), 2.4),
                (&format!("{l}/libgcc_s.so.1"), 0.15),
                (&format!("{l}/libz.so.1"), 0.1),
                (&format!("{l}/libssl.so.3"), 0.7),
                (&format!("{l}/libcrypto.so.3"), 4.5),
                (&format!("{l}/libsystemd.so.0"), 0.9),
                (&format!("{l}/libdbus-1.so.3"), 0.35),
            ],
        ),
        tier(
            "glib",
            &[
                (&format!("{l}/libglib-2.0.so.0"), 1.3),
                (&format!("{l}/libgobject-2.0.so.0"), 0.4),
                (&format!("{l}/libgio-2.0.so.0"), 2.0),
            ],
        ),
        tier(
            "gtk3",
            &[
                (&format!("{l}/libgtk-3.so.0"), 8.5),
                (&format!("{l}/libgdk-3.so.0"), 1.0),
                (&format!("{l}/libpango-1.0.so.0"), 0.4),
                (&format!("{l}/libcairo.so.2"), 1.2),
                (&format!("{l}/libharfbuzz.so.0"), 1.0),
                (&format!("{l}/libfreetype.so.6"), 0.8),
                (&format!("{l}/libfontconfig.so.1"), 0.3),
                (&format!("{l}/libpixman-1.so.0"), 0.7),
                ("/usr/share/fonts/noto/NotoSans-Regular.ttf", 0.6),
                ("/usr/share/icons/Adwaita/icon-theme.cache", 12.0),
            ],
        ),
        tier(
            "gtk4",
            &[
                (&format!("{l}/libgtk-4.so.1"), 10.0),
                (&format!("{l}/libadwaita-1.so.0"), 1.5),
                (&format!("{l}/libgraphene-1.0.so.0"), 0.2),
            ],
        ),
        tier(
            "qt6",
            &[
                (&format!("{l}/libQt6Core.so.6"), 7.0),
                (&format!("{l}/libQt6Gui.so.6"), 9.0),
                (&format!("{l}/libQt6Widgets.so.6"), 6.5),
                (&format!("{l}/libQt6Qml.so.6"), 5.0),
                (&format!("{l}/libQt6Quick.so.6"), 5.5),
                (&format!("{l}/libQt6Network.so.6"), 1.6),
                (&format!("{l}/libQt6DBus.so.6"), 0.8),
                (&format!("{l}/libKF6CoreAddons.so.6"), 8.0),
            ],
        ),
        tier(
            "mesa",
            &[
                (&format!("{l}/libLLVM.so.19.1"), 120.0),
                (&format!("{l}/libgallium-24.3.so"), 35.0),
                (&format!("{l}/libvulkan_intel.so"), 10.0),
                (&format!("{l}/libEGL_mesa.so.0"), 0.5),
                (&format!("{l}/libGLX_mesa.so.0"), 0.5),
            ],
        ),
        tier(
            "media",
            &[
                (&format!("{l}/libgstreamer-1.0.so.0"), 1.2),
                (&format!("{l}/libavcodec.so.61"), 12.0),
                (&format!("{l}/libavformat.so.61"), 2.5),
                (&format!("{l}/libavutil.so.59"), 1.0),
                (&format!("{l}/libpulse.so.0"), 0.4),
                (&format!("{l}/libpipewire-0.3.so.0"), 0.8),
            ],
        ),
        tier(
            "electron",
            &[
                ("/usr/lib/electron33/electron", 170.0),
                ("/usr/lib/electron33/libffmpeg.so", 3.0),
                ("/usr/lib/electron33/icudtl.dat", 10.0),
                ("/usr/lib/electron33/resources.pak", 15.0),
                ("/usr/lib/electron33/v8_context_snapshot.bin", 0.7),
            ],
        ),
        tier(
            "python3",
            &[
                (&format!("{l}/libpython3.12.so.1.0"), 6.0),
                ("/usr/lib/python3.12/lib-dynload/_ssl.cpython-312.so", 0.3),
                ("/usr/lib/python3/dist-packages/gi/_gi.cpython-312.so", 0.4),
            ],
        ),
        tier(
            "libreoffice",
            &[
                ("/usr/lib/libreoffice/program/libmergedlo.so", 95.0),
                ("/usr/lib/libreoffice/program/libswlo.so", 20.0),
                ("/usr/lib/libreoffice/program/libsclo.so", 18.0),
                ("/usr/lib/libreoffice/share/registry/main.xcd", 6.0),
            ],
        ),
        tier(
            "flatpak-runtime",
            &[
                ("/var/lib/flatpak/runtime/org.freedesktop.Platform/x86_64/24.08/active/files/lib/x86_64-linux-gnu/libc.so.6", 2.0),
                ("/var/lib/flatpak/runtime/org.freedesktop.Platform/x86_64/24.08/active/files/lib/x86_64-linux-gnu/libgtk-3.so.0", 8.5),
            ],
        ),
    ]
}

const BASE_GTK: &[&str] = &["base", "glib", "gtk3"];

fn apps() -> Vec<AppSpec> {
    use Days::*;
    vec![
        // (a) Always-on background.
        app("gnome-shell", 60.0, &["base", "glib", "gtk4", "mesa", "media"]).always_on(),
        app("pipewire", 6.0, &["base", "media"]).always_on(),
        app("evolution-data-server", 15.0, &["base", "glib"]).exe("/usr/libexec/evolution-data-server", "/usr/lib/evolution").always_on(),
        app("gsd-xsettings", 8.0, BASE_GTK).exe("/usr/libexec/gsd-xsettings", "/usr/lib/gnome-settings-daemon").always_on(),
        app("nextcloud", 25.0, &["base", "qt6"]).always_on(),
        app("tracker-miner-fs-3", 10.0, &["base", "glib"]).exe("/usr/libexec/tracker-miner-fs-3", "/usr/lib/tracker").always_on(),
        // (b) Daily routine.
        app("firefox", 250.0, &["base", "glib", "gtk3", "mesa", "media"]).daily(8, 55, 20.0, 0.97, All, 600.0),
        app("thunderbird", 180.0, &["base", "glib", "gtk3", "mesa"]).daily(9, 0, 10.0, 0.95, Weekdays, 480.0),
        app("slack", 40.0, &["base", "electron"]).daily(9, 5, 10.0, 0.9, Weekdays, 420.0),
        app("keepassxc", 12.0, &["base", "qt6"]).daily(9, 2, 5.0, 0.9, Weekdays, 3.0),
        app("spotify", 300.0, &["base", "glib", "gtk3", "mesa", "media"]).daily(13, 0, 45.0, 0.7, All, 120.0),
        app("deja-dup", 8.0, &["base", "glib", "gtk4", "python3"]).daily(18, 0, 5.0, 0.95, All, 10.0),
        app("steam", 150.0, &["base", "glib", "gtk3", "mesa"]).daily(20, 15, 30.0, 0.6, All, 180.0),
        // (c) Correlated sequences. Leaders are launched at random; followers
        // follow them with a delay.
        app("game-cyberpunk", 400.0, &["base", "mesa", "media"]).follows("steam", 0.85, 2.0, 150.0),
        app("code", 60.0, &["base", "electron"]).random(2.0, 9.5, 18.0, Weekdays, 90.0, Tag::Leader),
        app("gnome-terminal", 25.0, &["base", "glib", "gtk3"]).follows("code", 0.85, 1.0, 40.0).noise(1.0, 15.0),
        app("chromium", 220.0, &["base", "glib", "gtk3", "mesa", "media"]).follows("gnome-terminal", 0.6, 3.0, 30.0),
        app("darktable", 70.0, &["base", "glib", "gtk3", "mesa"]).random(0.3, 18.0, 23.0, All, 45.0, Tag::Leader),
        app("gimp", 90.0, &["base", "glib", "gtk3", "python3"]).follows("darktable", 0.6, 10.0, 30.0),
        app("lowriter", 5.0, &["base", "glib", "gtk3", "libreoffice"]).random(0.5, 9.0, 18.0, Weekdays, 40.0, Tag::Leader),
        app("evince", 15.0, BASE_GTK).follows("lowriter", 0.5, 5.0, 15.0).noise(0.5, 10.0),
        // (d) Weekly.
        app("zoom", 180.0, &["base", "qt6", "mesa", "media"]).weekly(0, 10, 0, 5.0, 0.9, 60.0),
        app("teams-for-linux", 30.0, &["base", "electron"]).weekly(2, 14, 0, 5.0, 0.9, 60.0),
        app("localc", 5.0, &["base", "glib", "gtk3", "libreoffice"]).weekly(4, 16, 30, 10.0, 0.95, 20.0),
        app("kdenlive", 300.0, &["base", "qt6", "mesa", "media"]).weekly(5, 10, 0, 20.0, 0.8, 120.0),
        app("blender", 380.0, &["base", "mesa", "python3"]).weekly(5, 15, 0, 30.0, 0.7, 120.0),
        app("virt-manager", 20.0, &["base", "glib", "gtk3", "python3"]).weekly(6, 19, 0, 20.0, 0.8, 60.0),
        // (e) Noise.
        app("nautilus", 12.0, &["base", "glib", "gtk4"]).noise(3.0, 8.0),
        app("gnome-calculator", 6.0, &["base", "glib", "gtk4"]).noise(0.5, 3.0),
        app("eog", 8.0, BASE_GTK).noise(1.0, 3.0),
        app("vlc", 30.0, &["base", "qt6", "media"]).noise(0.4, 40.0),
        app("gnome-system-monitor", 7.0, &["base", "glib", "gtk4"]).noise(0.3, 5.0),
        app("gnome-text-editor", 9.0, &["base", "glib", "gtk4"]).noise(1.5, 10.0),
        app("file-roller", 6.0, BASE_GTK).noise(0.2, 3.0),
        app("transmission-gtk", 7.0, BASE_GTK).noise(0.15, 120.0),
        app("discord", 50.0, &["base", "electron"]).noise(0.5, 60.0),
        app("obsidian", 35.0, &["base", "electron"]).noise(0.8, 30.0),
        app("inkscape", 110.0, &["base", "glib", "gtk3", "python3"]).noise(0.1, 30.0),
        app("audacity", 45.0, &["base", "glib", "gtk3", "media"]).noise(0.1, 30.0),
        app("loimpress", 5.0, &["base", "glib", "gtk3", "libreoffice"]).noise(0.1, 30.0),
        app("gnome-disks", 9.0, &["base", "glib", "gtk3"]).noise(0.05, 5.0),
        app("qbittorrent", 20.0, &["base", "qt6"]).noise(0.1, 60.0),
        // Not admissible under default exeprefix/mapprefix/minsize:
        app("htop", 1.0, &[]).noise(1.0, 10.0), // < minsize (no shared tiers)
        app("signal-desktop", 160.0, &["flatpak-runtime"]).exe(
            "/var/lib/flatpak/app/org.signal.Signal/x86_64/stable/active/files/bin/signal-desktop",
            "/var/lib/flatpak/app/org.signal.Signal/x86_64/stable/active/files/lib",
        ).daily(9, 10, 10.0, 0.8, Weekdays, 300.0),
        app("obs-appimage", 120.0, &["base"]).exe("/home/user/Applications/obs.AppImage", "/tmp/.mount_obs/usr/lib").noise(0.2, 60.0),
    ]
}

pub fn desktop(days: u32) -> Scenario {
    Scenario { name: "desktop".into(), days, cycle: 20, tiers: tiers(), apps: apps() }
}

/// Same as desktop, but on day 14 the evening game changes (old game is never
/// played again; a new one takes its place). Tests adaptation.
pub fn habit_shift(days: u32) -> Scenario {
    let mut sc = desktop(days);
    sc.name = "habit-shift".into();
    for a in sc.apps.iter_mut() {
        if a.name == "game-cyberpunk" {
            a.last_day = days / 2;
        }
    }
    sc.apps.push(
        app("game-baldursgate3", 380.0, &["base", "mesa", "media"])
            .follows("steam", 0.85, 2.0, 150.0)
            .days(days / 2, u32::MAX),
    );
    sc
}

/// Desktop without noise apps: isolates the structured patterns.
pub fn no_noise(days: u32) -> Scenario {
    let mut sc = desktop(days);
    sc.name = "no-noise".into();
    sc.apps.retain(|a| !matches!(a.patterns.first(), Some(Pattern::Random { tag: Tag::Noise, .. })));
    sc
}

/// Large synthetic population for CPU scaling: `n` apps, random tiers,
/// random sessions (~6 launches/day each, so many are active).
pub fn scaling(n: usize, days: u32) -> Scenario {
    let tier_names = ["glib", "gtk3", "gtk4", "qt6", "mesa", "media", "electron", "python3"];
    let mut apps = Vec::new();
    for i in 0..n {
        let t1 = tier_names[i % tier_names.len()];
        let t2 = tier_names[(i / 3 + 1) % tier_names.len()];
        apps.push(app(&format!("app{i:04}"), 5.0 + (i % 17) as f64 * 3.0, &["base", t1, t2]).random(
            6.0,
            0.0,
            24.0,
            Days::All,
            60.0,
            Tag::Noise,
        ));
    }
    Scenario { name: format!("scaling-{n}"), days, cycle: 20, tiers: tiers(), apps }
}
