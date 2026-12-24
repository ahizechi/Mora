#[path = "src/build_client_id.rs"]
mod build_client_id;
#[path = "src/release_notes_parse.rs"]
mod release_notes_parse;

/// Embed only this version's customer bullets. The full changelog holds internal history
/// that must not ship inside the binary.
fn build_release_notes() {
    println!("cargo:rerun-if-changed=../CHANGELOG.md");
    let changelog = std::fs::read_to_string("../CHANGELOG.md").expect("CHANGELOG.md");
    let version = std::env::var("CARGO_PKG_VERSION").expect("Cargo package version");
    let notes = release_notes_parse::notes(&changelog, &version);
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    std::fs::write(output.join("release-notes.txt"), notes.join("\n")).expect("release notes");
}

fn build_embedded_pages() {
    use std::{fmt::Write, fs, path::PathBuf};
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let read = |path: &str| {
        println!("cargo:rerun-if-changed={path}");
        fs::read_to_string(path).expect("bundled page source")
    };
    println!("cargo:rerun-if-changed=../ui/fonts/Geist-Variable.woff2");
    let mut font = String::from("data:font/woff2,");
    for byte in fs::read("../ui/fonts/Geist-Variable.woff2").expect("bundled Geist font") {
        write!(font, "%{byte:02X}").expect("writing to a string");
    }
    fs::write(output.join("geist-url.txt"), &font).expect("embedded font URL");
    let presentation = read("../ui/chat-presentation.js");
    let renderer = format!("{presentation}\n{}", read("../ui/chat-view.js"));
    let locale = format!("{}\n{}\nwindow.MoraSurface = MoraLocale.messages(document.documentElement.lang); MoraLocale.translateTemplate(MoraSurface);",
        "/*__MORA_CATALOGUE__*/", read("../ui/locale.js"));
    assert!(
        !locale.to_ascii_lowercase().contains("</script"),
        "an embedded localisation script contains a closing script tag"
    );
    for code in ["es", "fr", "de"] {
        let catalogue = read(&format!("../ui/locales/{code}.js"));
        assert!(
            !catalogue.to_ascii_lowercase().contains("</script"),
            "unsafe script terminator in {code} catalogue"
        );
    }
    let check_language = |name: &str, html: &str| {
        let root = html
            .trim_start()
            .strip_prefix("<!doctype html>")
            .unwrap_or(html)
            .trim_start();
        assert!(
            root.starts_with(r#"<html lang="en">"#),
            "{name} must start with the English HTML root used by Language::page"
        );
    };
    let audience = read("src/audience.html")
        .replace("__GEIST_FONT__", &font)
        .replace("__CHAT_STYLE__", &read("../ui/chat-view.css"))
        .replace("__CHAT_RENDERER__", &renderer);
    // The font goes in after the shared styles, which name it. waiting.html is written to disk
    // with the font's own address, so it keeps the placeholder.
    let shared = read("src/audience/dock-shared.css");
    let script = read("src/audience/dock-shared.js");
    let surface = |path: &str| {
        read(path)
            .replace("__DOCK_SHARED__", &shared)
            .replace("__DOCK_SCRIPT__", &script)
    };
    let dock = surface("src/audience/dock.html")
        .replace("__GEIST_FONT__", &font)
        .replace("__CHAT_PRESENTATION__", &presentation);
    let viewers = surface("src/audience/viewers.html")
        .replace("__GEIST_FONT__", &font)
        .replace("__CHAT_PRESENTATION__", &presentation);
    let expired = surface("src/audience/expired.html").replace("__GEIST_FONT__", &font);
    for (name, page) in [
        (
            "overlay.html",
            read("src/overlay.html").replace("__GEIST_FONT__", &font),
        ),
        ("audience.html", audience),
        ("dock.html", dock),
        ("viewers.html", viewers),
        ("expired.html", expired),
        ("waiting.html", surface("src/audience/waiting.html")),
    ] {
        check_language(name, &page);
        fs::write(
            output.join(name),
            page.replace("__MORA_SURFACE_LOCALE__", &locale),
        )
        .expect("embedded page");
    }
}

fn main() {
    build_embedded_pages();
    build_release_notes();
    println!("cargo:rerun-if-env-changed=MORA_BUILD_REVISION");
    // Local source edits must refresh identity too, even when the revision override
    // and Tauri configuration did not change. Cargo otherwise caches this script.
    for source in [
        "src",
        "../ui",
        "../crates/core/src",
        "../crates/relay/src",
        "Cargo.toml",
        "../Cargo.toml",
        "../Cargo.lock",
    ] {
        println!("cargo:rerun-if-changed={source}");
    }
    let revision = std::env::var("MORA_BUILD_REVISION")
        .ok()
        .filter(|value| value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let built_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("build clock")
        .as_secs();
    println!(
        "cargo:rustc-env=MORA_BUILD_ID={}-{}",
        revision.as_deref().unwrap_or("local"),
        built_at
    );
    // The optional Twitch badge sign-in embeds its public Client ID at build time.
    println!("cargo:rerun-if-env-changed=MORA_TWITCH_CLIENT_ID");
    println!("cargo:rerun-if-env-changed=USERPROFILE");
    println!("cargo:rerun-if-changed=src/build_client_id.rs");
    let local_id = std::env::var_os("USERPROFILE")
        .map(|profile| std::path::PathBuf::from(profile).join(".mora/twitch-client-id"));
    if let Some(path) = &local_id {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let id = match std::env::var("MORA_TWITCH_CLIENT_ID") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => local_id.and_then(|path| {
            // Reject unexpectedly large files before reading them.
            (std::fs::metadata(&path).ok()?.len() <= 1024)
                .then(|| std::fs::read_to_string(path).ok())
                .flatten()
        }),
        Err(_) => None,
    };
    // This Cargo directive embeds the public ID; do not print it as a diagnostic.
    if let Some(id) = id.as_deref().and_then(build_client_id::parse) {
        println!("cargo:rustc-env=MORA_TWITCH_CLIENT_ID={id}");
    } else {
        println!("cargo:rustc-env=MORA_TWITCH_CLIENT_ID=");
    }
    // Re-run (and re-embed the Windows resource icon) when the icon changes - otherwise
    // the compiled resource is cached and stale icons ship in the exe.
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    tauri_build::build();
}
