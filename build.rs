use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=web/dist");
    println!("cargo:rerun-if-changed=web/dist/index.html");

    if std::env::var_os("CARGO_FEATURE_DEV_NO_WEB").is_some() {
        return;
    }

    let index_html = Path::new("web/dist/index.html");
    if !index_html.is_file() {
        panic!(
            "web/dist/index.html was not found. Build the embedded SPA first:\n\
             \n  cd web && npm ci && npm run build\n\
             \nOr compile without the embedded SPA for backend-only CI using:\n\
             \n  cargo check --features dev-no-web\n"
        );
    }
}
