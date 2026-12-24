use std::process::Command;

fn main() {
    // tauri-build compiles icons/icon.ico into the executable, but does not ask Cargo to
    // run this script again when that file changes: an existing build folder would keep
    // the previous icon.
    println!("cargo:rerun-if-changed=icons/icon.ico");
    name_the_commit();
    tauri_build::build()
}

/// Tells a release build which commit it is made from (`LUMACLIP_COMMIT`, with a "+" when
/// something was changed since) and of which day that is (`LUMACLIP_BUILT`). Without git,
/// for example from a source archive, it does not know, and nothing is said about it.
fn name_the_commit() {
    // Other builds would have to be made again after every commit.
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    let git = |args: &[&str]| {
        let answer = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(answer.stdout).ok()?;
        answer.status.success().then(|| text.trim().to_string())
    };
    // An archive that was unpacked inside another repository must not name that one's commit.
    if git(&["rev-parse", "--show-prefix"]).as_deref() != Some("apps/lumaclip-studio/src-tauri/") {
        return;
    }
    let (Some(commit), Some(day)) =
        (git(&["rev-parse", "--short", "HEAD"]), git(&["show", "-s", "--format=%cs", "HEAD"]))
    else {
        return;
    };
    let is_changed = git(&["diff", "--quiet", "HEAD"]).is_none();
    println!("cargo:rustc-env=LUMACLIP_COMMIT={commit}{}", if is_changed { "+" } else { "" });
    println!("cargo:rustc-env=LUMACLIP_BUILT={day}");
    for source in ["src", "../src", "../../../crates"] {
        println!("cargo:rerun-if-changed={source}");
    }
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={log}");
    }
}
