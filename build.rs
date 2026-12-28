use std::{env, path::PathBuf, process::Command};

fn main() {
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
    let destination = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("items");
    let result = Command::new(env::var_os("DOTNET").unwrap_or_else(|| "dotnet".into()))
        .arg("build")
        .arg(source.join("Items.csproj"))
        .args([
            "--configuration",
            "Release",
            "--nologo",
            "-p:RestoreLockedMode=true",
            "--artifacts-path",
        ])
        .arg(destination)
        .status()
        .expect("Install the .NET 8 SDK to build the V Rising inventory plugin.");
    assert!(
        result.success(),
        "Could not compile the V Rising inventory plugin."
    );
}
