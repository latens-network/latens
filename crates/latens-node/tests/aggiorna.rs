//! `latens update` su un nodo acceso: il programma viene sostituito mentre gira, riparte da sé con
//! quello nuovo, allo stesso indirizzo, e quello di prima si può cancellare.

use latens_node::update::install::{install, restart_running, Kind};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(
            t.elapsed() < Duration::from_secs(90),
            "tempo scaduto: {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Risposta di `/api/...`: (stato, corpo).
fn ask(data: &Path, method: &str, path: &str) -> Option<(u16, String)> {
    use std::io::{Read, Write};
    let (addr, token) = latens_node::web::saved_address(data)?;
    let mut s = std::net::TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(20))).ok()?;
    write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-Latens-Token: {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some((
        out.split(' ').nth(1)?.parse().ok()?,
        out.split_once("\r\n\r\n")?.1.into(),
    ))
}

struct Close<'a>(&'a Path, std::process::Child);
impl Drop for Close<'_> {
    fn drop(&mut self) {
        let _ = ask(self.0, "POST", "/api/quit");
        std::thread::sleep(Duration::from_secs(3));
        let _ = self.1.kill();
        let _ = self.1.wait();
    }
}

#[test]
fn sostituito_mentre_gira() {
    let tmp = tempfile::tempdir().unwrap();
    let (inst, data) = (tmp.path().join("programma"), tmp.path().join("dati"));
    let name = format!("latens{}", std::env::consts::EXE_SUFFIX);
    let pack = tmp.path().join("latens-nuovo");
    std::fs::create_dir_all(&inst).unwrap();
    std::fs::create_dir_all(&pack).unwrap();
    for d in [&inst, &pack] {
        std::fs::copy(env!("CARGO_BIN_EXE_latens"), d.join(&name)).unwrap();
    }
    let archive = tmp
        .path()
        .join(if cfg!(windows) { "p.zip" } else { "p.tar.gz" });
    let tar = if cfg!(windows) {
        r"C:\Windows\System32\tar.exe"
    } else {
        "tar"
    };
    let ok = Command::new(tar)
        .args(["-a", "-cf"])
        .arg(&archive)
        .arg("-C")
        .arg(tmp.path())
        .arg("latens-nuovo")
        .status()
        .unwrap();
    assert!(ok.success());

    let child = Command::new(inst.join(&name))
        .args(["app", "--headless", "--data"])
        .arg(&data)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _close = Close(&data, child);
    wait("avvio", || {
        ask(&data, "GET", "/api/status").is_some_and(|r| r.0 == 200)
    });
    let before = latens_node::web::saved_address(&data);
    // `latens update` senza `--data` deve trovare questo nodo dai suoi argomenti.
    #[cfg(target_os = "linux")]
    assert_eq!(
        latens_node::update::install::running_data(&inst.canonicalize().unwrap()),
        Some(data.clone())
    );

    install(
        &Kind::Files(inst.clone()),
        &archive,
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    let old = inst.join(format!("{name}.precedente"));
    assert!(old.exists() && inst.join(&name).exists());
    // Il nodo è ancora acceso, con il programma di prima.
    assert_eq!(ask(&data, "GET", "/api/status").unwrap().0, 200);

    let asked = Instant::now();
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(restart_running(&data)));
    wait("ripartenza", || {
        let waited = asked.elapsed().as_millis() as u64;
        ask(&data, "GET", "/api/status").is_some_and(|(st, body)| {
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            st == 200 && v["uptime_ms"].as_u64().is_some_and(|u| u < waited)
        })
    });
    assert_eq!(latens_node::web::saved_address(&data), before);
    // Su Windows un programma acceso non si cancella: se ci si riesce, gira quello nuovo.
    #[cfg(windows)]
    wait("fine del programma di prima", || {
        std::fs::remove_file(&old).is_ok()
    });
    #[cfg(target_os = "linux")]
    {
        let new = std::fs::canonicalize(inst.join(&name)).unwrap();
        let exe = std::fs::read_link(format!("/proc/{}/exe", _close.1.id())).unwrap();
        assert_eq!(exe, new);
    }
}

/// Un aggiornamento che per tre avvii è finito male: al quarto il nodo rimette da sé il programma
/// di prima, riparte con quello e non riprova più quella versione.
#[test]
fn torna_indietro_da_solo() {
    let tmp = tempfile::tempdir().unwrap();
    let (inst, data) = (tmp.path().join("programma"), tmp.path().join("dati"));
    std::fs::create_dir_all(&inst).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let name = format!("latens{}", std::env::consts::EXE_SUFFIX);
    let (exe, old) = (inst.join(&name), inst.join(format!("{name}.precedente")));
    std::fs::copy(env!("CARGO_BIN_EXE_latens"), &exe).unwrap();
    // Lo stesso programma, riconoscibile da un byte in coda.
    let mut b = std::fs::read(env!("CARGO_BIN_EXE_latens")).unwrap();
    b.push(0);
    std::fs::copy(&exe, &old).unwrap();
    std::fs::write(&old, &b).unwrap();
    let state = data.join("aggiornamenti.json");
    let v = env!("CARGO_PKG_VERSION");
    std::fs::write(
        &state,
        serde_json::json!({"pending": {"version": v, "replaced": [[exe, old]], "starts": 3, "was_online": true}})
            .to_string(),
    )
    .unwrap();
    let child = Command::new(&exe)
        .args(["app", "--headless", "--data"])
        .arg(&data)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _close = Close(&data, child);
    let read = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&state).unwrap_or_default()).unwrap_or_default()
    };
    wait("ritorno al programma di prima", || {
        !old.exists() && std::fs::metadata(&exe).is_ok_and(|m| m.len() == b.len() as u64)
    });
    assert_eq!(read()["failed"], serde_json::json!([v]));
    assert!(read()["pending"].is_null());
    // Riparte, e resta acceso.
    std::thread::sleep(Duration::from_secs(5));
    wait("ripartenza", || {
        ask(&data, "GET", "/api/status").is_some_and(|r| r.0 == 200)
    });
    #[cfg(target_os = "linux")]
    {
        let run = std::fs::read_link(format!("/proc/{}/exe", _close.1.id())).unwrap();
        assert_eq!(std::fs::metadata(run).unwrap().len(), b.len() as u64);
    }
}
