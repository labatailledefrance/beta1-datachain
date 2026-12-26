//! Fragments tile × commune (`fragments.bin`, format de `beta1_common::fragments`), pour
//! le serveur (A-19) : pour chaque tile des départements, les communes de sa section
//! `communes` et les habitants de la tile dans chacune. Le serveur y répartit les zombies
//! des tiles inertes entre leurs communes (vue contrôle, C-02).
//!
//! Lus dans les paquets déjà écrits, comme les lieux : les départements ne sont pas
//! recalculés. Chaque tile n'appartient qu'à un département (celui de son centre).

use std::path::{Path, PathBuf};

use beta1_common::fragments::{Fragment, Fragments};
use beta1_common::geo::TileId;
use beta1_common::tile::{SectionId, sections};
use rayon::prelude::*;

use crate::erreur::{Contexte, Res};
use crate::tuile;

/// Une tile et ses fragments.
type TileFragments = (TileId, Vec<Fragment>);

/// Fragments des tiles d'un département : (tile, fragments), tiles sans section `communes`
/// (mer, étranger) omises.
fn departement(dossier: &Path) -> Res<Vec<TileFragments>> {
    let paquets = dossier.join("paquets");
    let mut fichiers: Vec<PathBuf> = std::fs::read_dir(&paquets)
        .ctx(paquets.display())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "p07"))
        .collect();
    fichiers.sort();
    let mut out = Vec::new();
    for f in fichiers {
        tuile::lire_paquet(
            &f,
            |_, _| true,
            |id, t| {
                let Some(s) = t.section(SectionId::Communes).map_err(|_| "section communes illisible")? else {
                    return Ok(());
                };
                let c = sections::communes(&s).map_err(|_| "section communes invalide")?;
                let fragments: Vec<Fragment> =
                    c.fragments.iter().map(|x| Fragment { code: x.code, habitants: x.inhabitants }).collect();
                if !fragments.is_empty() {
                    out.push((id, fragments));
                }
                Ok(())
            },
        )?;
    }
    Ok(out)
}

/// Fragments de toutes les tiles des départements `dossiers`.
pub fn calculer(dossiers: &[PathBuf]) -> Res<Fragments> {
    let parts: Vec<Res<Vec<TileFragments>>> = dossiers.par_iter().map(|d| departement(d)).collect();
    let mut tiles = Vec::new();
    for p in parts {
        tiles.extend(p?);
    }
    tiles.sort_by_key(|(t, _)| *t);
    let avant = tiles.len();
    tiles.dedup_by_key(|(t, _)| *t);
    if tiles.len() != avant {
        println!("fragments : {} tiles en double ignorées", avant - tiles.len());
    }
    Fragments::new(tiles).map_err(|_| "fragments : bornes ou ordre invalides".into())
}

/// Écrit `fragments.bin` ; rend l'empreinte (16 caractères hexadécimaux).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let x = calculer(dossiers)?;
    let b = x.encode(|c| crate::zst(c, 19).unwrap_or_default());
    if Fragments::decode(&b).ok().as_ref() != Some(&x) {
        return Err("fragments : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let n: usize = x.tiles().iter().map(|(_, f)| f.len()).sum();
    let plusieurs = x.tiles().iter().filter(|(_, f)| f.len() > 1).count();
    println!(
        "fragments : {} tiles, {n} fragments ({plusieurs} tiles à plusieurs communes), {} octets, {:.1} s",
        x.tiles().len(),
        b.len(),
        t0.elapsed().as_secs_f64()
    );
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}
