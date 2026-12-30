//! Installa un pacchetto già controllato, nel modo giusto per come Latens è installato qui, e fa
//! ripartire il nodo se è acceso.

use anyhow::{bail, ensure, Context, Result};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// Com'è installato questo programma.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Installer di Windows, in questa cartella.
    WindowsSetup(PathBuf),
    /// Programmi in una cartella: zip di Windows, archivio di Linux o macOS, file copiati a mano.
    Files(PathBuf),
    /// `Latens.app`.
    MacApp(PathBuf),
    AppImage(PathBuf),
    Deb,
    Rpm,
}

/// Il file AppImage da cui gira questo programma. `APPIMAGE` da sola non basta: la ereditano anche i
/// programmi lanciati da un'altra AppImage (un terminale, per esempio), e si sostituirebbe quella.
pub fn appimage() -> Option<PathBuf> {
    let mounted = std::fs::canonicalize(std::env::var_os("APPDIR")?).ok()?;
    let exe = std::fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
    (exe.starts_with(mounted) && image.is_file()).then_some(image)
}

impl Kind {
    pub fn detect() -> Result<Kind> {
        let exe = std::env::current_exe()?;
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(image) = appimage() {
            return Ok(Kind::AppImage(image));
        }
        let dir = exe
            .parent()
            .context("cartella del programma")?
            .to_path_buf();
        if cfg!(target_os = "linux") && exe == Path::new("/usr/bin/latens") {
            let owned = |cmd: &str, arg: &str| {
                Command::new(cmd)
                    .arg(arg)
                    .arg("/usr/bin/latens")
                    .output()
                    .is_ok_and(|o| o.status.success())
            };
            if owned("dpkg", "-S") {
                return Ok(Kind::Deb);
            }
            if owned("rpm", "-qf") {
                return Ok(Kind::Rpm);
            }
        }
        Ok(Self::from_dir(&dir))
    }

    fn from_dir(dir: &Path) -> Kind {
        if cfg!(windows) && dir.join("unins000.exe").exists() {
            return Kind::WindowsSetup(dir.to_path_buf());
        }
        let app = dir.parent().and_then(Path::parent);
        match app {
            Some(app)
                if dir.ends_with("Contents/MacOS")
                    && app.extension().is_some_and(|e| e == "app") =>
            {
                Kind::MacApp(app.to_path_buf())
            }
            _ => Kind::Files(dir.to_path_buf()),
        }
    }

    /// Nome del pacchetto nel manifesto.
    pub fn package(&self) -> Option<String> {
        self.package_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    fn package_for(&self, os: &str, arch: &str) -> Option<String> {
        let deb = match arch {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            _ => return None,
        };
        Some(match (self, os) {
            (Kind::Deb, _) => format!("latens_{deb}.deb"),
            (Kind::Rpm, _) => format!("latens.{arch}.rpm"),
            (Kind::AppImage(_), _) if arch == "x86_64" => "Latens-x86_64.AppImage".into(),
            (Kind::WindowsSetup(_), _) if arch == "x86_64" => "Latens-windows-x64-setup.exe".into(),
            (Kind::MacApp(_), _) => "Latens-macos-universal.zip".into(),
            (Kind::Files(_), "windows") if arch == "x86_64" => "latens-windows-x64.zip".into(),
            (Kind::Files(_), "macos") => "latens-macos-universal.tar.gz".into(),
            (Kind::Files(_), "linux") => format!("latens-linux-{arch}.tar.gz"),
            _ => return None,
        })
    }

    /// Serve l'amministratore e non lo siamo?
    pub fn needs_admin(&self) -> bool {
        match self {
            #[cfg(unix)]
            Kind::Deb | Kind::Rpm => effective_user() != 0,
            Kind::Files(d) => !writable(d),
            Kind::AppImage(f) | Kind::MacApp(f) => !f.parent().is_some_and(writable),
            _ => false,
        }
    }
}

/// Utente effettivo, dal proprietario di un file appena creato: evita codice `unsafe`.
#[cfg(unix)]
fn effective_user() -> u32 {
    use std::os::unix::fs::MetadataExt;
    tempfile::tempfile()
        .and_then(|f| f.metadata())
        .map(|m| m.uid())
        .unwrap_or(u32::MAX)
}

fn writable(dir: &Path) -> bool {
    tempfile::Builder::new()
        .prefix(".latens-")
        .tempfile_in(dir)
        .is_ok()
}

/// Installa `package`. Chi chiama ha già controllato che sia quello del manifesto. Dopo, il
/// programma nuovo deve avviarsi e dire la sua versione; se no torna quello di prima, dove si può.
/// Restituisce cosa ha sostituito, per [`roll_back`].
pub fn install(kind: &Kind, package: &Path, version: &str) -> Result<Vec<(PathBuf, PathBuf)>> {
    match kind {
        Kind::Deb => run(Command::new("dpkg").arg("-i").arg(package)).map(|_| vec![]),
        // `--replacepkgs`: riesce anche se il pacchetto risulta già installato ma il file no.
        // `--nosignature`: le Fedora dalla 45 rifiutano i pacchetti senza la firma propria degli
        // .rpm. Questo è già stato controllato, byte per byte, contro il manifesto attestato.
        Kind::Rpm => run(Command::new("rpm")
            .args(["-U", "--replacepkgs", "--nosignature"])
            .arg(package))
        .map(|_| vec![]),
        Kind::AppImage(target) => {
            executable(package)?;
            let mut swap = Swap::default();
            swap.put(package, target)?;
            swap.keep_if(|| Ok(()))
        }
        Kind::Files(dir) => {
            let tmp = tempfile::tempdir()?;
            let from = unpack(package, tmp.path())?;
            let mut swap = Swap::default();
            let mut any = false;
            for name in ["latens", "latens-app"] {
                let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
                let (src, dst) = (from.join(&file), dir.join(&file));
                // Si sostituisce quello che c'è: chi ha copiato solo `latens` resta con quello.
                if dst.exists() && src.exists() {
                    swap.put(&src, &dst)?;
                    any = true;
                }
            }
            ensure!(any, "il pacchetto non contiene i programmi");
            let main = dir.join(format!("latens{}", std::env::consts::EXE_SUFFIX));
            swap.keep_if(|| probe(&main, version))
        }
        Kind::MacApp(app) => {
            let tmp = tempfile::tempdir()?;
            let from = unpack(package, tmp.path())?;
            let mut swap = Swap::default();
            swap.put(&from, app)?;
            swap.keep_if(|| probe(&app.join("Contents/MacOS/latens"), version))
        }
        Kind::WindowsSetup(dir) => {
            // Un programma acceso non si può sovrascrivere ma si può rinominare: l'installer trova
            // il posto libero e il nodo resta acceso finché non riparte con quello nuovo.
            let mut swap = Swap::default();
            for f in ["latens.exe", "latens-app.exe"] {
                swap.set_aside(&dir.join(f))?;
            }
            swap.keep_if(|| {
                run(Command::new(package).args([
                    "/VERYSILENT",
                    "/SUPPRESSMSGBOXES",
                    "/NORESTART",
                    "/NOCLOSEAPPLICATIONS",
                ]))?;
                probe(&dir.join("latens.exe"), version)
            })
        }
    }
}

fn run(cmd: &mut Command) -> Result<()> {
    let out = cmd
        .output()
        .with_context(|| format!("{:?}", cmd.get_program()))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        bail!("{}: {}", out.status, text.trim());
    }
    Ok(())
}

/// Il programma nuovo si avvia e dice la versione giusta?
fn probe(exe: &Path, version: &str) -> Result<()> {
    if !exe.exists() {
        return Ok(()); // c'era solo l'altro programma
    }
    let out = Command::new(exe).arg("--version").output()?;
    let said = String::from_utf8_lossy(&out.stdout);
    ensure!(
        out.status.success() && said.split_whitespace().last() == Some(version),
        "il programma nuovo non risponde come previsto: {}",
        said.trim()
    );
    Ok(())
}

/// Estrae con gli strumenti del sistema e restituisce la sola cartella contenuta.
fn unpack(package: &Path, into: &Path) -> Result<PathBuf> {
    if cfg!(target_os = "macos") && package.extension().is_some_and(|e| e == "zip") {
        run(Command::new("ditto")
            .args(["-x", "-k"])
            .arg(package)
            .arg(into))?;
    } else {
        // Anche su Windows 10 e successivi: legge pure gli zip. Percorso completo, perché nella
        // PATH può esserci un `tar` diverso che gli zip non li legge.
        let tar = match std::env::var_os("SystemRoot") {
            Some(root) if cfg!(windows) => PathBuf::from(root).join("System32").join("tar.exe"),
            _ => PathBuf::from("tar"),
        };
        run(Command::new(tar)
            .arg("-xf")
            .arg(package)
            .arg("-C")
            .arg(into))?;
    }
    let dirs: Vec<PathBuf> = std::fs::read_dir(into)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    match dirs.as_slice() {
        [one] => Ok(one.clone()),
        _ => bail!("contenuto del pacchetto inatteso"),
    }
}

fn executable(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn remove(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Sostituzioni che si possono annullare: quello di prima resta accanto con `.precedente`.
#[derive(Default)]
struct Swap {
    done: Vec<(PathBuf, PathBuf)>,
}

impl Swap {
    fn set_aside(&mut self, target: &Path) -> Result<()> {
        if !target.exists() {
            return Ok(());
        }
        let mut old = beside(target, ".precedente");
        // Su Windows quello di due versioni fa può essere ancora acceso: si usa un altro nome.
        for i in 2.. {
            match remove(&old) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) if i > 9 => return Err(e.into()),
                Err(_) => old = beside(target, &format!(".precedente{i}")),
            }
        }
        std::fs::rename(target, &old).with_context(|| target.display().to_string())?;
        self.done.push((target.to_path_buf(), old));
        Ok(())
    }

    fn put(&mut self, new: &Path, target: &Path) -> Result<()> {
        // Prima la copia sullo stesso disco, poi lo scambio, che è immediato.
        let ready = beside(target, ".nuovo");
        let _ = remove(&ready);
        let copied = copy_all(new, &ready).and_then(|_| self.set_aside(target));
        if let Err(e) = copied {
            let _ = remove(&ready);
            self.undo();
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&ready, target) {
            self.undo();
            return Err(e.into());
        }
        Ok(())
    }

    fn keep_if(mut self, check: impl FnOnce() -> Result<()>) -> Result<Vec<(PathBuf, PathBuf)>> {
        match check() {
            Ok(()) => Ok(self.done),
            Err(e) => {
                self.undo();
                Err(e)
            }
        }
    }

    fn undo(&mut self) {
        for (target, old) in self.done.drain(..).rev() {
            let _ = remove(&target);
            let _ = std::fs::rename(&old, &target);
        }
    }
}

/// Rimette i programmi di prima. Quelli nuovi, forse ancora accesi, restano accanto con
/// `.scartato`.
pub fn roll_back(replaced: &[(PathBuf, PathBuf)]) -> Result<()> {
    ensure!(
        !replaced.is_empty() && replaced.iter().all(|(_, old)| old.exists()),
        "la versione di prima non c'è più"
    );
    for (target, old) in replaced {
        let bad = beside(target, ".scartato");
        let _ = remove(&bad);
        if target.exists() {
            std::fs::rename(target, &bad)?;
        }
        if let Err(e) = std::fs::rename(old, target) {
            let _ = std::fs::rename(&bad, target);
            return Err(e.into());
        }
        let _ = remove(&bad);
    }
    Ok(())
}

/// Copia un file o una cartella, con permessi e collegamenti.
fn copy_all(from: &Path, to: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.is_dir() {
        std::fs::create_dir(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_all(&e.path(), &to.join(e.file_name()))?;
        }
        return Ok(());
    }
    #[cfg(unix)]
    if meta.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::File::open(to)?.sync_all().or_else(|e| {
        // Windows non lo permette su un file aperto in sola lettura.
        if cfg!(windows) {
            Ok(())
        } else {
            Err(e)
        }
    })?;
    Ok(())
}

/// Chiede al nodo acceso con questa cartella dati di ripartire. `false` se non è acceso o non lo
/// sa fare (fino alla 0.3.2).
pub async fn restart_running(data: &Path) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some((addr, token)) = crate::web::saved_address(data) else {
        return false;
    };
    let ask = async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        let req = format!(
            "POST /api/restart HTTP/1.1\r\nHost: {addr}\r\nx-latens-token: {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await?;
        std::io::Result::Ok(buf.starts_with(b"HTTP/1.1 200"))
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), ask)
        .await
        .is_ok_and(|r| r.unwrap_or(false))
}

/// Cartella dati del nodo acceso che usa i programmi di `dir`, letta dai suoi argomenti. Serve sui
/// server, dove il servizio ha una cartella scelta da chi lo ha installato e `sudo latens update`
/// non può indovinarla. Va chiesta prima di sostituire i programmi.
#[cfg(target_os = "linux")]
pub fn running_data(dir: &Path) -> Option<PathBuf> {
    let programs = [dir.join("latens"), dir.join("latens-app")];
    let me = std::process::id().to_string();
    for p in std::fs::read_dir("/proc").ok()?.flatten() {
        let pid = p.file_name();
        if pid == me.as_str() || !pid.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(exe) = std::fs::read_link(p.path().join("exe")) else {
            continue; // di un altro utente, o già finito
        };
        if !programs.contains(&exe) {
            continue;
        }
        let args = std::fs::read(p.path().join("cmdline")).unwrap_or_default();
        let cwd = std::fs::read_link(p.path().join("cwd")).unwrap_or_default();
        if let Some(d) = data_arg(&args)
            .map(|d| cwd.join(d))
            .filter(|d| is_running(d))
        {
            return Some(d);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub fn running_data(_dir: &Path) -> Option<PathBuf> {
    None
}

/// Il valore di `--data` tra argomenti separati da zeri.
#[cfg(target_os = "linux")]
fn data_arg(args: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let path = |b: &[u8]| (!b.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(b)));
    let mut it = args.split(|b| *b == 0);
    while let Some(a) = it.next() {
        if a == b"--data" {
            return path(it.next()?);
        }
        if let Some(v) = a.strip_prefix(b"--data=") {
            return path(v);
        }
    }
    None
}

/// C'è un nodo acceso con questa cartella dati?
pub fn is_running(data: &Path) -> bool {
    crate::web::saved_address(data).is_some_and(|(addr, _)| {
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)).is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// I nomi devono essere quelli che produce `release.yml` (passo dei nomi senza versione).
    #[test]
    fn nomi_dei_pacchetti() {
        let d = PathBuf::from("/x");
        let n = |k: &Kind, os: &str, arch: &str| k.package_for(os, arch);
        assert_eq!(
            n(&Kind::Deb, "linux", "x86_64").unwrap(),
            "latens_amd64.deb"
        );
        assert_eq!(
            n(&Kind::Deb, "linux", "aarch64").unwrap(),
            "latens_arm64.deb"
        );
        assert_eq!(
            n(&Kind::Rpm, "linux", "aarch64").unwrap(),
            "latens.aarch64.rpm"
        );
        assert_eq!(
            n(&Kind::Files(d.clone()), "linux", "x86_64").unwrap(),
            "latens-linux-x86_64.tar.gz"
        );
        assert_eq!(
            n(&Kind::Files(d.clone()), "windows", "x86_64").unwrap(),
            "latens-windows-x64.zip"
        );
        assert_eq!(
            n(&Kind::Files(d.clone()), "macos", "aarch64").unwrap(),
            "latens-macos-universal.tar.gz"
        );
        assert_eq!(n(&Kind::AppImage(d.clone()), "linux", "aarch64"), None);
        assert_eq!(n(&Kind::Files(d), "linux", "riscv64"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn legge_la_cartella_dati() {
        let d = |a: &[u8]| data_arg(a);
        assert_eq!(
            d(b"latens\0app\0--headless\0--data\0/a b\0"),
            Some("/a b".into())
        );
        assert_eq!(d(b"latens\0app\0--data=/x\0"), Some("/x".into()));
        assert_eq!(d(b"latens\0app\0--data"), None);
        assert_eq!(d(b"latens-app\0"), None);
    }

    #[test]
    fn riconosce_l_app_di_macos() {
        assert_eq!(
            Kind::from_dir(Path::new("/Applications/Latens.app/Contents/MacOS")),
            Kind::MacApp("/Applications/Latens.app".into())
        );
        assert_eq!(
            Kind::from_dir(Path::new("/opt/latens")),
            Kind::Files("/opt/latens".into())
        );
    }

    #[cfg(unix)]
    fn script(path: &Path, version: &str) {
        std::fs::write(path, format!("#!/bin/sh\necho latens {version}\n")).unwrap();
        executable(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sostituisce_e_torna_indietro() {
        let t = tempfile::tempdir().unwrap();
        let (inst, pack) = (t.path().join("inst"), t.path().join("latens-0.4.0"));
        std::fs::create_dir_all(&inst).unwrap();
        std::fs::create_dir_all(&pack).unwrap();
        script(&inst.join("latens"), "0.3.2");
        script(&pack.join("latens"), "0.4.0");
        script(&pack.join("latens-app"), "0.4.0");
        let tgz = t.path().join("p.tar.gz");
        run(Command::new("tar")
            .arg("czf")
            .arg(&tgz)
            .arg("-C")
            .arg(t.path())
            .arg("latens-0.4.0"))
        .unwrap();
        let kind = Kind::Files(inst.clone());
        // Il pacchetto dice 0.4.0 ma ne aspettavamo un'altra: resta tutto com'era.
        assert!(install(&kind, &tgz, "0.5.0").is_err());
        probe(&inst.join("latens"), "0.3.2").unwrap();
        assert_eq!(std::fs::read_dir(&inst).unwrap().count(), 1);
        // Quella giusta: si sostituisce solo il programma che c'era.
        install(&kind, &tgz, "0.4.0").unwrap();
        probe(&inst.join("latens"), "0.4.0").unwrap();
        probe(&inst.join("latens.precedente"), "0.3.2").unwrap();
        assert!(!inst.join("latens-app").exists());
        // Una seconda volta non si inceppa sul `.precedente`.
        script(&inst.join("latens"), "0.3.3");
        let replaced = install(&kind, &tgz, "0.4.0").unwrap();
        // E si può tornare indietro anche dopo, una volta sola.
        roll_back(&replaced).unwrap();
        probe(&inst.join("latens"), "0.3.3").unwrap();
        assert!(roll_back(&replaced).is_err());
        assert_eq!(std::fs::read_dir(&inst).unwrap().count(), 1);
    }
}
