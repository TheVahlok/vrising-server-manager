use std::{env, fs, path::PathBuf, process::Command};

fn compile_icon(out_dir: &std::path::Path) {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-env-changed=WindowsSdkVerBinPath");

    let sdk_compiler = env::var_os("WindowsSdkVerBinPath")
        .map(|dir| PathBuf::from(dir).join("x64/rc.exe"))
        .filter(|path| path.is_file());
    let installed_compiler = || {
        let kits = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
        fs::read_dir(kits)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("x64/rc.exe"))
            .filter(|path| path.is_file())
            .max()
    };
    let compiler = sdk_compiler
        .or_else(installed_compiler)
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let resource = out_dir.join("app.res");
    let result = Command::new(compiler)
        .current_dir("assets")
        .arg("/nologo")
        .arg("/fo")
        .arg(&resource)
        .arg("app.rc")
        .status()
        .expect("Install the Windows SDK to compile the application icon.");
    assert!(result.success(), "Could not compile the application icon.");
    println!(
        "cargo:rustc-link-arg-bin=vrising-server-manager={}",
        resource.display()
    );
}

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    compile_icon(&out_dir);
    let source = PathBuf::from("server-plugin");
    for file in [
        "Items.csproj",
        "NuGet.Config",
        "Plugin.cs",
        "packages.lock.json",
    ] {
        println!("cargo:rerun-if-changed={}", source.join(file).display());
    }
    println!("cargo:rerun-if-env-changed=DOTNET");
    let destination = out_dir.join("items");
    // Force deterministic Roslyn compilation: otherwise identical Plugin.cs builds in different
    // Cargo OUT_DIR folders (cargo test vs cargo build vs release) embed differing build metadata
    // and produce distinct DLL hashes, which makes the byte-level plugin updater loop and fail.
    let result = Command::new(env::var_os("DOTNET").unwrap_or_else(|| "dotnet".into()))
        .arg("build")
        .arg(source.join("Items.csproj"))
        .args([
            "--configuration",
            "Release",
            "--nologo",
            "-p:RestoreLockedMode=true",
            "-p:Deterministic=true",
            "--no-incremental",
            "--artifacts-path",
        ])
        .arg(&destination)
        .status()
        .expect("Install the .NET 8 SDK to build the V Rising inventory plugin.");
    assert!(
        result.success(),
        "Could not compile the V Rising inventory plugin."
    );
}
