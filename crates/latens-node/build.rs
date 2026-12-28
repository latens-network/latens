//! Su Windows incorpora l'icona nell'eseguibile. Se il compilatore delle risorse
//! non è disponibile, la build prosegue senza icona (solo un avviso).
fn main() {
    // Windows dà al primo thread 1 MB di pila (Linux 8): l'avvio in un binario non ottimizzato non
    // ci sta. Ne prenotiamo 8 anche lì; la memoria si occupa solo se serve.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let flag = match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => "/STACK:8388608",
            _ => "-Wl,--stack,8388608",
        };
        println!("cargo:rustc-link-arg-bins={flag}");
    }
    println!("cargo:rerun-if-changed=assets/latens.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/latens.ico");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icona dell'eseguibile non incorporata: {e}");
        }
    }
}
