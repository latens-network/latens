//! Codice di emergenza: 24 parole su carta, da cui nasce una chiave Ed25519. Firma pochi ordini:
//! bloccare una versione, accorciare l'attesa, cambiare repository o il codice stesso.
//!
//! Un ordine è un testo da pubblicare insieme agli aggiornamenti. Ogni nodo conserva quelli già
//! visti: chi glieli nasconde dopo non li annulla.

use super::{parse_exact, Trust, Version};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Ordini conservati al massimo.
pub const MAX_ORDERS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    /// Ora (Unix) in cui è stato firmato: dà l'ordine tra gli ordini.
    pub seq: u64,
    /// `block`, `hurry`, `repo`, `key`.
    pub order: String,
    /// Versione, `proprietario/nome#numero`, oppure chiave pubblica in esadecimale.
    pub value: String,
    pub signature: String,
}

/// Cosa valgono gli ordini applicati in fila.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effect {
    pub blocked: BTreeSet<Version>,
    pub hurry: BTreeSet<Version>,
}

impl Order {
    fn signing_bytes(seq: u64, order: &str, value: &str) -> Vec<u8> {
        format!("latens v1 emergency order\n{seq}\n{order}\n{value}").into_bytes()
    }

    pub fn sign(key: &SigningKey, seq: u64, order: &str, value: &str) -> Result<Order> {
        ensure!(valid(order, value), "ordine non valido");
        let sig = key.sign(&Self::signing_bytes(seq, order, value));
        Ok(Order {
            seq,
            order: order.into(),
            value: value.into(),
            signature: hex(&sig.to_bytes()),
        })
    }

    fn signed_by(&self, key: &[u8; 32]) -> bool {
        let (Ok(key), Some(sig)) = (VerifyingKey::from_bytes(key), unhex::<64>(&self.signature))
        else {
            return false;
        };
        key.verify_strict(
            &Self::signing_bytes(self.seq, &self.order, &self.value),
            &Signature::from_bytes(&sig),
        )
        .is_ok()
    }
}

fn parse_repo(v: &str) -> Option<(&str, &str)> {
    let (repo, id) = v.split_once('#')?;
    let (owner, name) = repo.split_once('/')?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && !s.starts_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (ok(owner)
        && ok(name)
        && !id.is_empty()
        && id.len() <= 20
        && id.bytes().all(|b| b.is_ascii_digit()))
    .then_some((repo, id))
}

fn valid(order: &str, value: &str) -> bool {
    match order {
        "block" | "hurry" => parse_exact(value).is_some(),
        "repo" => parse_repo(value).is_some(),
        "key" => unhex::<32>(value)
            .is_some_and(|k| VerifyingKey::from_bytes(&k).is_ok_and(|k| !k.is_weak())),
        _ => false,
    }
}

/// Aggiunge a `known` gli ordini nuovi e validi, poi calcola di chi ci si fida e cosa è bloccato.
///
/// Si parte sempre da ciò che è scritto nel programma e si applicano gli ordini dal più vecchio.
/// Dopo un cambio di codice valgono solo quelli firmati con il nuovo, e un ordine arrivato tardi
/// con una data precedente al cambio non si accetta: potrebbe averlo firmato chi ha trovato il
/// foglio vecchio.
pub fn merge(base: &Trust, known: &mut Vec<Order>, received: Vec<Order>) -> (Trust, Effect) {
    let last_key = known
        .iter()
        .filter(|o| o.order == "key")
        .map(|o| o.seq)
        .max()
        .unwrap_or(0);
    let mut all = std::mem::take(known);
    for o in received.into_iter().take(MAX_ORDERS) {
        if o.seq > last_key && !all.contains(&o) {
            all.push(o);
        }
    }
    all.sort_by(|a, b| (a.seq, &a.signature).cmp(&(b.seq, &b.signature)));
    let mut trust = base.clone();
    let mut effect = Effect::default();
    for o in all {
        let Some(key) = trust.emergency_key else {
            break;
        };
        if known.len() >= MAX_ORDERS || !valid(&o.order, &o.value) || !o.signed_by(&key) {
            continue;
        }
        match o.order.as_str() {
            "block" => effect.blocked.extend(parse_exact(&o.value)),
            "hurry" => effect.hurry.extend(parse_exact(&o.value)),
            "repo" => {
                if let Some((repo, id)) = parse_repo(&o.value) {
                    trust.repo = repo.into();
                    trust.repo_id = id.into();
                }
            }
            _ => trust.emergency_key = unhex::<32>(&o.value),
        }
        known.push(o);
    }
    (trust, effect)
}

/// Nuovo codice: le 24 parole e la chiave pubblica da mettere nel programma.
pub fn new_code() -> Result<(String, SigningKey)> {
    let mut entropy = [0u8; 32];
    getrandom::fill(&mut entropy).map_err(|e| anyhow::anyhow!("{e}"))?;
    let words = bip39::Mnemonic::from_entropy(&entropy)?.to_string();
    let key = key_from_words(&words)?;
    Ok((words, key))
}

/// Le parole, con spazi e maiuscole qualsiasi. L'ultima contiene un controllo: un errore di
/// scrittura si riconosce quasi sempre.
pub fn key_from_words(words: &str) -> Result<SigningKey> {
    let clean = words
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let m = bip39::Mnemonic::parse_in(bip39::Language::English, &clean)?;
    ensure!(m.word_count() == 24, "servono 24 parole");
    let entropy: [u8; 32] = m
        .to_entropy()
        .try_into()
        .ok()
        .context("servono 24 parole")?;
    Ok(SigningKey::from_bytes(&blake3::derive_key(
        "latens 2026-12 emergency update code v1",
        &entropy,
    )))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(k: &SigningKey) -> Trust {
        Trust {
            emergency_key: Some(k.verifying_key().to_bytes()),
            ..Trust::default()
        }
    }

    #[test]
    fn parole_andata_e_ritorno() {
        let (words, key) = new_code().unwrap();
        assert_eq!(words.split(' ').count(), 24);
        let messy = format!("  {} \n", words.to_uppercase().replace(' ', "  "));
        assert_eq!(key_from_words(&messy).unwrap().to_bytes(), key.to_bytes());
        let mut w: Vec<&str> = words.split(' ').collect();
        w.pop();
        assert!(key_from_words(&w.join(" ")).is_err());
        assert!(key_from_words(&"abandon ".repeat(24)).is_err());
    }

    /// La stessa frase deve dare la stessa chiave anche tra dieci anni.
    #[test]
    fn chiave_stabile_nel_tempo() {
        let k = key_from_words(&format!("{}art", "abandon ".repeat(23))).unwrap();
        assert_eq!(
            hex(&k.verifying_key().to_bytes()),
            "1cdbe5938b11bebfb736d00de8e5ae385429e8e4820af97a10405a891b319ad8"
        );
    }

    #[test]
    fn blocco_e_fretta() {
        let k = SigningKey::from_bytes(&[1; 32]);
        let other = SigningKey::from_bytes(&[2; 32]);
        let mut known = vec![];
        let good = Order::sign(&k, 10, "block", "0.4.0").unwrap();
        let fake = Order::sign(&other, 11, "block", "0.4.1").unwrap();
        let mut touched = Order::sign(&k, 12, "block", "0.4.2").unwrap();
        touched.value = "0.4.3".into();
        let hurry = Order::sign(&k, 13, "hurry", "0.4.4").unwrap();
        let (t, e) = merge(
            &base(&k),
            &mut known,
            vec![fake, hurry.clone(), touched, good.clone()],
        );
        assert_eq!(t, base(&k));
        assert_eq!(e.blocked, [(0, 4, 0)].into());
        assert_eq!(e.hurry, [(0, 4, 4)].into());
        assert_eq!(known, vec![good, hurry]);
        // Se poi qualcuno li nasconde, restano.
        let (_, e2) = merge(&base(&k), &mut known, vec![]);
        assert_eq!(e, e2);
        // Senza chiave nel programma non vale nessun ordine.
        let none = Trust {
            emergency_key: None,
            ..Trust::default()
        };
        let (_, e3) = merge(&none, &mut known.clone(), vec![]);
        assert_eq!(e3, Effect::default());
        assert!(Order::sign(&k, 1, "block", "0.4").is_err());
        assert!(Order::sign(&k, 1, "repo", "a/b/c#1").is_err());
    }

    #[test]
    fn cambio_di_codice_e_repository() {
        let (k1, k2) = (
            SigningKey::from_bytes(&[1; 32]),
            SigningKey::from_bytes(&[2; 32]),
        );
        let pk2 = hex(&k2.verifying_key().to_bytes());
        let rotate = Order::sign(&k1, 20, "key", &pk2).unwrap();
        let mv = Order::sign(&k2, 30, "repo", "altri/latens#42").unwrap();
        let mut known = vec![];
        let (t, _) = merge(&base(&k1), &mut known, vec![mv, rotate]);
        assert_eq!(
            (t.repo.as_str(), t.repo_id.as_str()),
            ("altri/latens", "42")
        );
        assert_eq!(t.emergency_key, Some(k2.verifying_key().to_bytes()));
        // Il foglio vecchio non vale più: né con una data nuova né con una precedente al cambio.
        for seq in [15, 40] {
            let old = Order::sign(&k1, seq, "block", "0.5.0").unwrap();
            let (_, e) = merge(&base(&k1), &mut known, vec![old]);
            assert_eq!(e, Effect::default(), "{seq}");
        }
        assert_eq!(known.len(), 2);
    }
}
