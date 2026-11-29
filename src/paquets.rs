//! Liste nationale des paquets (`paquets.bin`, format de `beta1_common::paquets`) :
//! les paquets `bloc_x{bx}_y{by}.p07` de chaque département, pour que le
//! client sache où lire une tile par plages HTTP (H-06).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use beta1_common::paquets::{Bloc, Paquets};

use crate::erreur::{Contexte, Res};

/// `bloc_x9_y427.p07` → (9, 427).
pub fn bloc(nom: &str) -> Option<Bloc> {
    let r = nom.strip_prefix("bloc_x")?.strip_suffix(".p07")?;
    let (x, y) = r.split_once("_y")?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

/// Paquets des départements `dossiers` (nommés `Dxxx`), écrits dans `sortie` ;
/// rend l'empreinte du fichier (16 caractères hexadécimaux).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let mut d: BTreeMap<String, Vec<Bloc>> = BTreeMap::new();
    for dossier in dossiers {
        let nom = dossier
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| beta1_common::paquets::nom_valide(n))
            .ctx(format!("{} : nom de département invalide", dossier.display()))?;
        let p = dossier.join("paquets");
        let mut blocs = Vec::new();
        for e in std::fs::read_dir(&p).ctx(p.display())? {
            let e = e.ctx(p.display())?;
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.ends_with(".p07") {
                blocs.push(bloc(&n).ctx(format!("{} : nom de paquet inattendu", e.path().display()))?);
            }
        }
        d.insert(nom.to_owned(), blocs);
    }
    let x = Paquets::new(d).map_err(|_| "paquets : département vide ou trop de paquets")?;
    let b = x.encode(|c| crate::zst(c, 19).unwrap_or_default());
    if Paquets::decode(&b).ok().as_ref() != Some(&x) {
        return Err("paquets : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    println!("paquets : {} départements, {} paquets, {} octets", x.departements().len(), x.len(), b.len());
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noms() {
        assert_eq!(bloc("bloc_x9_y427.p07"), Some((9, 427)));
        assert_eq!(bloc("bloc_x-1_y-3.p07"), Some((-1, -3)));
        assert_eq!(bloc("bloc_x9_y427.p07.partiel"), None);
        assert_eq!(bloc("index.p07"), None);
    }
}
