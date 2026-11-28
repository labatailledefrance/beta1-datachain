//! Index national des tiles (`index.bin`, format de `beta1_common::index`) :
//! l'en-tête de chaque tile de la publication (drapeaux, part de bâti,
//! habitants), en un fichier que le serveur lit au démarrage et que le client
//! télécharge une fois (A-01, H-06).
//!
//! Seul l'en-tête de chaque tile est lu, à son décalage dans le paquet : 790 759
//! lectures de 26 octets, un paquet par thread.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use beta1_common::index::{NationalIndex, TileInfo};
use beta1_common::tile::{self, HEADER, PACK_SIDE, pack_index_len};
use rayon::prelude::*;

use crate::erreur::{Contexte, Res};

/// Lit les en-têtes des tiles d'un paquet.
fn paquet(f: &Path) -> Res<Vec<TileInfo>> {
    let fic = File::open(f).ctx(f.display())?;
    let mut b = vec![0; pack_index_len((PACK_SIDE * PACK_SIDE) as usize)];
    let n = lire_au_plus(&fic, &mut b, 0).ctx(f.display())?;
    let entrees =
        tile::decode_pack_index(&b[..n]).map_err(|_| format!("{} : index de paquet invalide", f.display()))?;
    let mut h = [0; HEADER];
    entrees
        .iter()
        .map(|e| {
            fic.read_exact_at(&mut h, e.offset).ctx(f.display())?;
            let en_tete = tile::decode_header(&h)
                .map_err(|_| format!("{} : tile ({}, {}) : en-tête invalide", f.display(), e.ix, e.iy))?;
            if (en_tete.ix, en_tete.iy) != (e.ix, e.iy) {
                return Err(format!(
                    "{} : tile ({}, {}) rangée en ({}, {})",
                    f.display(),
                    en_tete.ix,
                    en_tete.iy,
                    e.ix,
                    e.iy
                )
                .into());
            }
            TileInfo::from_header(&en_tete).ok_or_else(|| {
                format!("{} : tile ({}, {}) : zone {} inconnue", f.display(), e.ix, e.iy, en_tete.zone).into()
            })
        })
        .collect()
}

/// Lit jusqu'à remplir `b` ou atteindre la fin du fichier ; rend le nombre d'octets lus.
fn lire_au_plus(f: &File, b: &mut [u8], depuis: u64) -> std::io::Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match f.read_at(&mut b[n..], depuis + n as u64)? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Index des départements `dossiers`, écrit dans `sortie` (relu avant d'être
/// renommé) ; rend l'empreinte du fichier (16 caractères hexadécimaux).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let mut paquets = Vec::new();
    for d in dossiers {
        let dossier = d.join("paquets");
        let mut v: Vec<PathBuf> = std::fs::read_dir(&dossier)
            .ctx(dossier.display())?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<Vec<_>, _>>()
            .ctx(dossier.display())?;
        v.retain(|p| p.extension().is_some_and(|x| x == "p07"));
        paquets.extend(v);
    }
    paquets.sort();
    let lus: Vec<Vec<TileInfo>> = paquets.par_iter().map(|f| paquet(f)).collect::<Res<_>>()?;
    let tiles: Vec<TileInfo> = lus.into_iter().flatten().collect();
    let n = tiles.len();
    let x = NationalIndex::new(tiles).map_err(|_| "index : tile en double entre deux paquets")?;
    let lecture = t0.elapsed().as_secs_f64();
    let b = x.encode(|corps| zstd::bulk::compress(corps, 19).unwrap_or_default());
    if NationalIndex::decode(&b).ok().as_ref() != Some(&x) {
        return Err("index : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let habitants: u64 = x.tiles().iter().map(|t| u64::from(t.inhabitants)).sum();
    let terre = x.tiles().iter().filter(|t| t.flags & 1 != 0).count();
    println!(
        "index : {n} tiles ({terre} terre), {} paquets, {habitants} habitants ; lecture {lecture:.1} s ; corps {:.2} Mo, fichier {:.2} Mo",
        paquets.len(),
        x.encode_body().len() as f64 / 1e6,
        b.len() as f64 / 1e6
    );
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}
