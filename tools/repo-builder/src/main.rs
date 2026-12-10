use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ed25519_dalek::SigningKey;
use lumen_ext_host::{sha256_hex, sign_sha256_hex, CompiledExtension, SandboxLimits};
use lumen_model::{ExtensionManifest, RepoExtensionEntry, RepoIndex};
use lumen_net::NetClient;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct KeyFile {
    secret_key_hex: String,
    public_key_hex: String,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("repo-builder error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => cmd_keygen(&args[1..]),
        Some("build") => cmd_build(&args[1..]),
        _ => Err(
            "Penggunaan:\n  repo-builder keygen --out <key.json>\n  repo-builder build --key <key.json> --name <nama> --base-url <url> --out-dir <dir> <file.wasm...>"
                .to_string(),
        ),
    }
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let out = flag_value(args, "--out").ok_or("argumen --out wajib diisi")?;
    let mut rng = OsRng;
    let signing = SigningKey::generate(&mut rng);
    let key_file = KeyFile {
        secret_key_hex: hex::encode(signing.to_bytes()),
        public_key_hex: hex::encode(signing.verifying_key().to_bytes()),
    };
    let json = serde_json::to_string_pretty(&key_file).map_err(|e| e.to_string())?;
    let out_path = Path::new(&out);
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(out_path, json).map_err(|e| e.to_string())?;
    println!("Kunci dibuat di {out}");
    println!("Public key: {}", key_file.public_key_hex);
    Ok(())
}

fn cmd_build(args: &[String]) -> Result<(), String> {
    let key_path = flag_value(args, "--key").ok_or("argumen --key wajib diisi")?;
    let name = flag_value(args, "--name").ok_or("argumen --name wajib diisi")?;
    let base_url = flag_value(args, "--base-url").ok_or("argumen --base-url wajib diisi")?;
    let out_dir = flag_value(args, "--out-dir").ok_or("argumen --out-dir wajib diisi")?;
    let wasm_files = positional_args(args);
    if wasm_files.is_empty() {
        return Err("minimal satu file .wasm harus diberikan".to_string());
    }

    let key_raw = std::fs::read_to_string(&key_path).map_err(|e| e.to_string())?;
    let key_file: KeyFile = serde_json::from_str(&key_raw).map_err(|e| e.to_string())?;
    let secret_bytes: [u8; 32] = hex::decode(key_file.secret_key_hex.trim())
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "panjang secret_key bukan 32 byte".to_string())?;
    let signing_key = SigningKey::from_bytes(&secret_bytes);
    let public_key = hex::encode(signing_key.verifying_key().to_bytes());

    let out_path = PathBuf::from(&out_dir);
    std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;

    let net = NetClient::new().map_err(|e| e.to_string())?;
    let base = base_url.trim_end_matches('/');
    let mut entries = Vec::new();

    for file in wasm_files {
        let wasm_bytes = std::fs::read(&file).map_err(|e| format!("{file}: {e}"))?;
        let compiled = CompiledExtension::compile(&wasm_bytes)
            .map_err(|e| format!("{file}: gagal kompilasi/ABI: {e}"))?;
        let manifest: ExtensionManifest = compiled
            .call_json(
                "manifest",
                &serde_json::json!({}),
                "repo-builder",
                &net,
                HashMap::new(),
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(Mutex::new(Vec::new())),
                &SandboxLimits::default(),
            )
            .map_err(|e| format!("{file}: gagal membaca manifest: {e}"))?;

        let sha = sha256_hex(&wasm_bytes);
        let signature = sign_sha256_hex(&signing_key, &sha);
        let target_name = format!("{}.wasm", manifest.id);
        std::fs::write(out_path.join(&target_name), &wasm_bytes).map_err(|e| e.to_string())?;

        entries.push(RepoExtensionEntry {
            id: manifest.id,
            name: manifest.name,
            version: manifest.version,
            abi_version: compiled.abi_version(),
            kinds: manifest.kinds,
            icon_url: manifest.icon_url,
            url_wasm: format!("{base}/{target_name}"),
            sha256: sha,
            signature,
        });
    }

    let index = RepoIndex {
        name,
        public_key,
        extensions: entries,
    };
    let json = serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?;
    std::fs::write(out_path.join("index.json"), json).map_err(|e| e.to_string())?;
    println!(
        "index.json selesai ditulis di {} ({} ekstensi)",
        out_path.join("index.json").display(),
        index.extensions.len()
    );
    Ok(())
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn positional_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i].starts_with("--") {
            i += 2;
        } else {
            out.push(args[i].clone());
            i += 1;
        }
    }
    out
}
