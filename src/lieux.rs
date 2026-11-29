//! Lieux d'intérêt de la carte (`lieux.bin`, format de `beta1_common::lieux`),
//! pour le client (C-02, C-03) : les lieux des tiles (section `lieux`) des
//! catégories du jeu, et une liste écrite à la main (`sources/lieux.csv` :
//! FOB Ouessant, CTM de Rosnay, poches de survivants).
//!
//! Seules les tiles citées par le `lieux.csv` de chaque département sont
//! relues, une lecture par tile.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use beta1_common::geo::Pos;
use beta1_common::geodesie::{self, Geo};
use beta1_common::lieux::{CATEGORIES, Lieu, Lieux};
use beta1_common::tile::sections::{self, Geometry};
use beta1_common::tile::{self, PACK_SIDE, SectionId, codes, pack_index_len};

use crate::erreur::{Contexte, Res};

/// Liste écrite à la main, compilée dans le binaire.
pub const MANUELS: &str = include_str!("../sources/lieux.csv");

fn categorie(nom: &str) -> Option<u8> {
    CATEGORIES.iter().position(|c| *c == nom).map(|k| k as u8)
}

/// Catégorie du jeu d'un lieu de tile (type, précision) ; `None` : pas affiché.
pub fn categorie_tile(kind: u8, detail: &str) -> Option<u8> {
    match codes::label(codes::PLACE_KINDS, kind)? {
        "Mairie" => categorie("mairies"),
        "Port" | "Gare maritime" => categorie("ports"),
        "Gare" => categorie("gares"),
        "Aérodrome" | "Piste" => categorie("aerien"),
        "Enceinte militaire" => categorie("militaire"),
        "Centrale électrique (CNPE)" if detail.to_lowercase().contains("nucl") => categorie("cnpe"),
        _ => None,
    }
}

/// Lieux écrits à la main : `categorie,zone,lat,lon,nom`.
pub fn manuels(csv: &str) -> Res<Vec<Lieu>> {
    let mut v = Vec::new();
    for (n, l) in csv.lines().enumerate().skip(1).filter(|(_, l)| !l.trim().is_empty()) {
        let c: Vec<&str> = l.splitn(5, ',').collect();
        let [cat, zone, lat, lon, nom] = c[..] else { return Err(format!("lieux.csv:{} : 5 champs", n + 1).into()) };
        let categorie = categorie(cat).ctx(format!("lieux.csv:{} : catégorie {cat}", n + 1))?;
        let g = Geo { lat: lat.parse().ctx("latitude")?, lon: lon.parse().ctx("longitude")? };
        let pos = geodesie::dans_zone(zone.parse().ctx("zone")?, g).ctx(format!("lieux.csv:{} : hors zone", n + 1))?;
        v.push(Lieu { categorie, pos, nom: nom.to_owned() });
    }
    Ok(v)
}

/// Tiles (ix dans la zone, iy) citées par le `lieux.csv` d'un département.
fn tiles_citees(dossier: &Path) -> Res<BTreeSet<(i32, i32)>> {
    let f = dossier.join("lieux.csv");
    let texte = std::fs::read_to_string(&f).ctx(f.display())?;
    let mut s = BTreeSet::new();
    for l in texte.lines().skip(1) {
        // Les deux derniers champs (ix, iy) ne sont jamais entre guillemets.
        let mut it = l.rsplitn(3, ',');
        let (Some(iy), Some(ix)) = (it.next(), it.next()) else { continue };
        if let (Ok(ix), Ok(iy)) = (ix.parse(), iy.parse()) {
            s.insert((ix, iy));
        }
    }
    Ok(s)
}

/// Centre d'une géométrie (m, local à la tile).
fn centre(g: &Geometry) -> Option<[f32; 2]> {
    let pts: Vec<[f32; 2]> = match g {
        Geometry::Empty => return None,
        Geometry::Point(p) => return Some(*p),
        Geometry::Lines(l) => l.iter().flatten().map(|p| [p[0], p[1]]).collect(),
        Geometry::Polygons(p) => p.iter().filter_map(|r| r.first()).flatten().copied().collect(),
    };
    let n = pts.len() as f32;
    (n > 0.0).then(|| [pts.iter().map(|p| p[0]).sum::<f32>() / n, pts.iter().map(|p| p[1]).sum::<f32>() / n])
}

/// Lieux des tiles citées d'un département.
fn departement(dossier: &Path) -> Res<Vec<Lieu>> {
    let citees = tiles_citees(dossier)?;
    let mut par_paquet: BTreeMap<(i32, i32), Vec<(i32, i32)>> = BTreeMap::new();
    for &(ix, iy) in &citees {
        par_paquet.entry(tile::pack_of(ix, iy)).or_default().push((ix, iy));
    }
    let mut out = Vec::new();
    for ((bx, by), voulues) in par_paquet {
        let f = dossier.join(format!("paquets/bloc_x{bx}_y{by}.p07"));
        let Ok(fic) = File::open(&f) else { continue };
        let taille = fic.metadata().ctx(f.display())?.len();
        let mut b = vec![0; (pack_index_len((PACK_SIDE * PACK_SIDE) as usize) as u64).min(taille) as usize];
        fic.read_exact_at(&mut b, 0).ctx(f.display())?;
        let index = tile::decode_pack_index(&b).map_err(|_| format!("{} : index invalide", f.display()))?;
        for e in index.iter().filter(|e| voulues.contains(&(e.ix, e.iy))) {
            let mut t = vec![0; e.len as usize];
            fic.read_exact_at(&mut t, e.offset).ctx(f.display())?;
            let h = tile::decode_header(&t).map_err(|_| format!("{} : en-tête invalide", f.display()))?;
            let Some(id) = h.tile() else { continue };
            let tuile = tile::decode(&t, false).map_err(|_| format!("{} : tile invalide", f.display()))?;
            let Some(s) = tuile.section(SectionId::Places).map_err(|_| "section lieux illisible")? else { continue };
            for p in sections::places(&s).map_err(|_| "section lieux invalide")? {
                if let (Some(categorie), Some(c)) = (categorie_tile(p.kind, &p.detail), centre(&p.geometry)) {
                    out.push(Lieu { categorie, pos: Pos { tile: id, local: c }.normalized(), nom: p.name.clone() });
                }
            }
        }
    }
    Ok(out)
}

/// Lieux des départements `dossiers` et de la liste écrite à la main, écrits
/// dans `sortie` ; rend l'empreinte (16 caractères hexadécimaux).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let mut v = manuels(MANUELS)?;
    for d in dossiers {
        v.extend(departement(d)?);
    }
    let x = Lieux::new(v).map_err(|_| "lieux : catégorie, nom ou nombre invalide")?;
    let b = x.encode(|c| crate::zst(c, 19).unwrap_or_default());
    if Lieux::decode(&b).ok().as_ref() != Some(&x) {
        return Err("lieux : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let mut n = [0usize; CATEGORIES.len()];
    for l in x.lieux() {
        n[usize::from(l.categorie)] += 1;
    }
    let detail: Vec<String> =
        CATEGORIES.iter().zip(n).filter(|(_, k)| *k > 0).map(|(c, k)| format!("{c} {k}")).collect();
    println!(
        "lieux : {} ({}), {} octets, {:.1} s",
        x.lieux().len(),
        detail.join(", "),
        b.len(),
        t0.elapsed().as_secs_f64()
    );
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liste_ecrite_a_la_main() {
        let v = manuels(MANUELS).unwrap_or_else(|e| panic!("{e}"));
        let fob = v.iter().find(|l| l.nom == "FOB Ouessant").unwrap_or_else(|| panic!());
        assert_eq!((fob.pos.tile.zone_ix(), fob.pos.tile.iy), (102, 6847));
        assert_eq!(v.iter().filter(|l| l.categorie == categorie("survivants").unwrap_or(0)).count(), 3);
        assert_eq!(categorie_tile(0, ""), categorie("mairies"));
        assert_eq!(categorie_tile(1, "Centrale thermique"), None);
        assert!(manuels("x\nlune,0,0,0,a").is_err());
    }
}
