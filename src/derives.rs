//! Dérivés des sources (`derives/`) : une archive de l'IGN extraite, un paquet de relief. Longs à tirer, ils servent à toutes
//! les publications, sous un nom qui ne dit que leur département. Un **témoin**, à côté de chacun (`D029.gpkg.source`), dit de
//! quelles sources il est tiré : une nouvelle édition au manifeste le fait refaire, au lieu d'être passée sous silence.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::erreur::{Contexte, Res};

/// Version de l'extraction et des paquets de relief : à monter quand leur contenu change.
const VERSION: u32 = 1;

fn voisin(derive: &Path, suffixe: &str) -> PathBuf {
    let mut n = derive.as_os_str().to_owned();
    n.push(suffixe);
    n.into()
}

fn temoin(sources: &str) -> String {
    format!("version {VERSION}\n{sources}")
}

/// Le dérivé existe et il est tiré de ces `sources` ([`crate::manifeste::Source::identite`]). Sans témoin, il est d'avant les
/// témoins, quand le manifeste n'avait encore changé aucune édition : on lui en donne un.
pub fn a_jour(derive: &Path, sources: &str) -> Res<bool> {
    if !derive.exists() {
        return Ok(false);
    }
    let f = voisin(derive, ".source");
    match fs::read_to_string(&f) {
        Ok(t) => Ok(t == temoin(sources)),
        Err(e) if e.kind() == ErrorKind::NotFound => noter(derive, sources).map(|()| true),
        Err(e) => Err(e).ctx(f.display()),
    }
}

/// Note de quelles `sources` est tiré le dérivé. À faire une fois qu'il est écrit : interrompu entre les deux, le témoin de
/// l'édition d'avant le fait refaire.
pub fn noter(derive: &Path, sources: &str) -> Res<()> {
    let (f, partiel) = (voisin(derive, ".source"), voisin(derive, ".source.partiel"));
    fs::write(&partiel, temoin(sources)).ctx(partiel.display())?;
    fs::rename(&partiel, &f).ctx(f.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn une_nouvelle_edition_fait_refaire_le_derive() {
        let d = std::env::temp_dir().join(format!("derives-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let gpkg = d.join("D029.gpkg");
        assert!(!a_jour(&gpkg, "BDTOPO 2026-09\n").unwrap(), "absent");
        // D'avant les témoins : adopté, puis tenu à ses sources.
        fs::write(&gpkg, "x").unwrap();
        assert!(a_jour(&gpkg, "BDTOPO 2026-09\n").unwrap());
        assert!(d.join("D029.gpkg.source").is_file());
        assert!(a_jour(&gpkg, "BDTOPO 2026-09\n").unwrap());
        assert!(!a_jour(&gpkg, "BDTOPO 2027-03\n").unwrap(), "nouvelle édition");
        noter(&gpkg, "BDTOPO 2027-03\n").unwrap();
        assert!(a_jour(&gpkg, "BDTOPO 2027-03\n").unwrap());
        fs::remove_dir_all(&d).unwrap();
    }
}
