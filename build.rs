use std::path::Path;

fn emit_rerun_recursive(dir: &Path) {
    println!("cargo::rerun-if-changed={}", dir.display());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            emit_rerun_recursive(&path);
        } else if file_type.is_file() {
            println!("cargo::rerun-if-changed={}", path.display());
        }
    }
}

fn main() {
    let dist_dir = Path::new("web/dist");

    if std::env::var_os("CARGO_FEATURE_DEV_NO_WEB").is_some() {
        println!("cargo::rerun-if-changed={}", dist_dir.display());
        return;
    }

    let index_html = dist_dir.join("index.html");
    if !index_html.is_file() {
        println!("cargo::rerun-if-changed={}", dist_dir.display());
        panic!(
            "web/dist/index.html was not found. Build the embedded SPA first:\n\
             \n  cd web && npm ci && npm run build\n\
             \nOr compile without the embedded SPA for backend-only CI using:\n\
             \n  cargo check --features dev-no-web\n"
        );
    }

    emit_rerun_recursive(dist_dir);
}
