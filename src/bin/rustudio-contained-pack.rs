//! Pack a staged standalone bundle behind the normal player executable.
//!
//! Usage: rustudio-contained-pack PLAYER_EXECUTABLE BUNDLE_DIRECTORY OUTPUT

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    if let Err(error) = run() {
        eprintln!("contained executable pack failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    eprintln!("contained executable packing is only available on native targets");
}

#[cfg(not(target_arch = "wasm32"))]
fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let player = args.next().map(std::path::PathBuf::from)
        .ok_or("usage: rustudio-contained-pack PLAYER_EXECUTABLE BUNDLE_DIRECTORY OUTPUT")?;
    let bundle = args.next().map(std::path::PathBuf::from)
        .ok_or("usage: rustudio-contained-pack PLAYER_EXECUTABLE BUNDLE_DIRECTORY OUTPUT")?;
    let output = args.next().map(std::path::PathBuf::from)
        .ok_or("usage: rustudio-contained-pack PLAYER_EXECUTABLE BUNDLE_DIRECTORY OUTPUT")?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    rustudio_core::contained::write_single_file_executable(&player, &bundle, &output)?;
    println!("Created contained standalone executable: {}", output.display());
    Ok(())
}
