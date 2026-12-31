//! *Dipendono da te*: i contenuti condivisi di cui questo nodo è l'unica fonte completa che si
//! conosca, e quelli spariti dal disco mentre lo era. Si calcola dal catalogo già copiato, senza
//! traffico.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use iroh_blobs::Hash;
use serde::{Deserialize, Serialize};

use super::{now, App};

const FILE: &str = "dipendono.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sole {
    pub hash: String,
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// Da quando risulta l'unica fonte.
    pub since: u64,
    /// Solo per quelli spariti: download rimasti a metà, circa.
    #[serde(default)]
    pub waiting: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Depends {
    pub sole: Vec<Sole>,
    pub lost: Vec<Sole>,
}

/// Un contenuto annunciato adesso.
#[derive(Clone, Debug)]
struct Shared {
    name: String,
    path: PathBuf,
    size: u64,
    /// Nessun altro nel catalogo lo ha.
    alone: bool,
}

/// Il nuovo elenco a partire da quello di prima. `still_shared`: il percorso sta ancora in una
/// cartella che l'utente condivide. `gone`: non è più sul disco.
fn step(
    old: Depends,
    shared: &HashMap<String, Shared>,
    still_shared: impl Fn(&Path) -> bool,
    gone: impl Fn(&Path) -> bool,
    waiting: impl Fn(&str) -> usize,
    now: u64,
) -> Depends {
    let since: HashMap<String, u64> = old
        .sole
        .iter()
        .chain(&old.lost)
        .map(|s| (s.hash.clone(), s.since))
        .collect();
    let mut sole: Vec<Sole> = shared
        .iter()
        .filter(|(_, s)| s.alone)
        .map(|(h, s)| Sole {
            hash: h.clone(),
            name: s.name.clone(),
            path: s.path.clone(),
            size: s.size,
            since: since.get(h).copied().unwrap_or(now),
            waiting: 0,
        })
        .collect();
    sole.sort_by(|a, b| (a.since, &a.name).cmp(&(b.since, &b.name)));
    // Rinominato o spostato in un'altra cartella condivisa: l'hash c'è ancora. Tolto apposta
    // dall'interfaccia: la conferma l'ha già avuta. Cambiato: al suo posto c'è un altro file.
    let mut lost: Vec<Sole> = old
        .lost
        .into_iter()
        .filter(|s| !shared.contains_key(&s.hash) && still_shared(&s.path))
        .collect();
    for s in old.sole {
        if !shared.contains_key(&s.hash) && still_shared(&s.path) && gone(&s.path) {
            lost.push(Sole {
                waiting: waiting(&s.hash),
                ..s
            });
        }
    }
    Depends { sole, lost }
}

impl App {
    pub(super) fn load_depends(data_dir: &Path) -> Depends {
        std::fs::read(data_dir.join(FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Dopo ogni scansione delle condivisioni.
    pub(super) async fn update_depends(self: &Arc<Self>) {
        // Senza ancora il catalogo degli altri, tutto sembrerebbe solo nostro.
        let own = self.own_names();
        if !self
            .online_publishers
            .lock()
            .unwrap()
            .iter()
            .any(|p| !own.contains(p))
        {
            return;
        }
        let mut shared = HashMap::new();
        let mut add = |hash: &Option<String>, name: &str, path: &Path, size: u64| {
            if let Some(h) = hash {
                let s = Shared {
                    name: name.to_string(),
                    path: path.to_path_buf(),
                    size,
                    alone: false,
                };
                shared.entry(h.clone()).or_insert(s);
            }
        };
        for (p, s) in self.shares.lock().unwrap().iter() {
            add(&s.hash, &s.name, p, s.size);
        }
        for (p, f) in self.folders.lock().unwrap().iter() {
            add(&f.hash, &f.name, p, f.size);
        }
        // Anche i download finiti che forniamo: stanno dove l'utente li ha scaricati.
        for i in self.finished.items() {
            add(&Some(i.hash), &i.name, &i.path, i.size);
        }
        let app = self.clone();
        let shared = tokio::task::spawn_blocking(move || {
            for (h, s) in shared.iter_mut() {
                let Ok(hash) = h.parse::<Hash>() else {
                    continue;
                };
                s.alone = app.blocked_reason(hash.as_bytes()).is_none()
                    && app
                        .catalog_db
                        .lock()
                        .unwrap()
                        .others_with(hash.as_bytes(), &own)
                        .is_ok_and(|n| n == 0);
            }
            shared
        })
        .await;
        let Ok(shared) = shared else {
            return;
        };
        let roots: Vec<PathBuf> = {
            let c = self.config.lock().unwrap();
            let kept = self.downloads.lock().unwrap();
            let kept = kept
                .iter()
                .filter(|d| d.keep)
                .filter_map(|d| d.path.as_ref());
            c.shared_folders
                .iter()
                .chain(&c.published_folders)
                .chain(kept)
                .cloned()
                .collect()
        };
        let new = {
            let mut d = self.depends.lock().unwrap();
            let new = step(
                d.clone(),
                &shared,
                |p| roots.iter().any(|r| p.starts_with(r)),
                |p| !p.exists(),
                |h| {
                    h.parse()
                        .map_or(0, |h| self.slots.demand.unserved(h, now()))
                },
                now(),
            );
            if *d == new {
                return;
            }
            *d = new.clone();
            new
        };
        self.save_depends(&new);
    }

    fn save_depends(&self, d: &Depends) {
        if let Ok(b) = serde_json::to_vec(d) {
            let _ = std::fs::write(self.data_dir.join(FILE), b);
        }
    }

    pub fn depends_view(&self) -> Depends {
        self.depends.lock().unwrap().clone()
    }

    /// L'utente ha letto l'avviso di un file sparito.
    pub fn forget_lost(&self, hash: &str) {
        let d = {
            let mut d = self.depends.lock().unwrap();
            d.lost.retain(|s| s.hash != hash);
            d.clone()
        };
        self.save_depends(&d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(list: &[(&str, &str, bool)]) -> HashMap<String, Shared> {
        list.iter()
            .map(|(h, p, alone)| {
                let path = PathBuf::from(p);
                let name = path.file_name().unwrap().to_string_lossy().into();
                let s = Shared {
                    name,
                    path,
                    size: 1,
                    alone: *alone,
                };
                (h.to_string(), s)
            })
            .collect()
    }

    fn run(old: Depends, s: &[(&str, &str, bool)], root: &str, gone: bool, now: u64) -> Depends {
        step(
            old,
            &shared(s),
            |p| p.starts_with(root),
            |_| gone,
            |_| 10,
            now,
        )
    }

    #[test]
    fn unica_fonte_sparita_e_tornata() {
        let d = run(
            Depends::default(),
            &[("a", "/c/a", true), ("b", "/c/b", false)],
            "/c",
            false,
            100,
        );
        assert_eq!((d.sole.len(), d.sole[0].since, d.lost.len()), (1, 100, 0));
        // Spostato in un'altra cartella condivisa: stesso hash, stessa anzianità.
        let d = run(d, &[("a", "/c/x/a", true)], "/c", true, 200);
        assert_eq!((d.sole[0].since, d.lost.len()), (100, 0));
        // Cancellato: avviso, con i download rimasti a metà.
        let lost = run(d.clone(), &[], "/c", true, 300);
        assert!(lost.sole.is_empty());
        assert_eq!((lost.lost[0].waiting, lost.lost[0].since), (10, 100));
        // Resta finché non torna o non lo si congeda.
        assert_eq!(run(lost.clone(), &[], "/c", true, 400), lost);
        let back = run(lost, &[("a", "/c/a", true)], "/c", false, 500);
        assert_eq!((back.sole[0].since, back.lost.len()), (100, 0));
        // Sostituito da un altro contenuto, o tolto dall'interfaccia: nessun avviso.
        assert!(run(d.clone(), &[], "/c", false, 600).lost.is_empty());
        assert!(run(d, &[], "/altra", true, 600).lost.is_empty());
    }

    #[test]
    fn chi_non_ha_fatto_da_unica_fonte_non_avvisa() {
        let d = run(Depends::default(), &[("b", "/c/b", false)], "/c", false, 1);
        assert_eq!(run(d, &[], "/c", true, 2), Depends::default());
    }
}
