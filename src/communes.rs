//! Communes du jeu (`communes.bin`), pour le serveur et la carte du client
//! (A-15, G-04, mairies.md, cnpe.md, eau-potable.md) :
//!
//! - **voisines** : communes dont les polygones de la référence nationale
//!   partagent au moins deux sommets (la BD TOPO est topologiquement propre :
//!   un bord commun a les mêmes sommets des deux côtés) ;
//! - **mairie** : centre de la zone « Mairie » des tiles, rattachée à la
//!   commune de sa case (arrondissements de Paris, Lyon et Marseille compris) ;
//!   la plus grande si plusieurs ;
//! - **région électrique** : la centrale du jeu (CNPE, barrage, recalés par
//!   [`lieux`](crate::lieux)) la plus proche de la mairie, sinon du centre de la
//!   commune, dans la même zone de projection ; aucune outre-mer (électricité
//!   d'office) ;
//! - **zone d'eau** : l'usine d'eau potable la plus proche, même règle ;
//! - **nom** : celui de la référence nationale (vue contrôle du client, C-02).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use beta1_common::communes::{Centrale, Commune, Communes, Usine};
use beta1_common::geo::{Pos, TILE_SIZE, TileId};
use beta1_common::lieux::{CATEGORIES, Lieu, MAX_NOM};
use beta1_common::tile::codes;

use crate::erreur::{Contexte, Res};
use crate::gpkg::Polygone;
use crate::lieux::{self, LieuTile};
use crate::national;

/// Zone d'un fichier de référence nationale `z<zone>.bin` (ou `…-z<zone>.bin`).
fn zone_fichier(p: &Path) -> Res<u8> {
    let n = p.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    n.rsplit('-')
        .next()
        .and_then(|z| z.strip_prefix('z'))
        .and_then(|z| z.parse().ok())
        .ctx(format!("{} : zone illisible", p.display()))
}

/// Position d'un point (m) de la projection de la zone.
fn pos_zone(zone: u8, x: f64, y: f64) -> Option<Pos> {
    let t = f64::from(TILE_SIZE);
    let (ix, iy) = ((x / t).floor(), (y / t).floor());
    let tile = TileId::from_zone(zone, ix as i32, iy as i32)?;
    Some(Pos { tile, local: [(x - (ix * t + t / 2.0)) as f32, (y - (iy * t + t / 2.0)) as f32] })
}

/// Centre (moyenne des sommets de l'anneau extérieur) du plus grand polygone.
fn centre(polys: &[Polygone]) -> Option<[f64; 2]> {
    let aire = |p: &Polygone| {
        p.first().map_or(0.0, |a| {
            (0..a.len())
                .map(|k| a[k][0] * a[(k + 1) % a.len()][1] - a[(k + 1) % a.len()][0] * a[k][1])
                .sum::<f64>()
                .abs()
        })
    };
    let p = polys.iter().max_by(|a, b| aire(a).total_cmp(&aire(b)))?;
    let a = p.first().filter(|a| !a.is_empty())?;
    let n = a.len() as f64;
    Some([a.iter().map(|q| q[0]).sum::<f64>() / n, a.iter().map(|q| q[1]).sum::<f64>() / n])
}

/// Paires de communes voisines (indices croissants) : au moins deux sommets
/// communs, au centimètre.
pub fn voisines(polys: &[&[Polygone]]) -> BTreeSet<(usize, usize)> {
    let mut par_sommet: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (k, ps) in polys.iter().enumerate() {
        let mut vus = BTreeSet::new();
        for q in ps.iter().flatten().flatten() {
            vus.insert(((q[0] * 100.0).round() as i64, (q[1] * 100.0).round() as i64));
        }
        for s in vus {
            par_sommet.entry(s).or_default().push(k);
        }
    }
    let mut n: BTreeMap<(usize, usize), u32> = BTreeMap::new();
    for ks in par_sommet.values().filter(|ks| ks.len() > 1) {
        for (i, &a) in ks.iter().enumerate() {
            for &b in &ks[i + 1..] {
                *n.entry((a.min(b), a.max(b))).or_default() += 1;
            }
        }
    }
    n.into_iter().filter(|(_, k)| *k >= 2).map(|(p, _)| p).collect()
}

/// Indice du point de `cibles` le plus proche de `p` dans la même zone.
fn plus_proche(p: Pos, cibles: &[Pos]) -> Option<u32> {
    cibles
        .iter()
        .enumerate()
        .filter(|(_, c)| c.tile.zone() == p.tile.zone())
        .min_by(|a, b| p.distance(*a.1).total_cmp(&p.distance(*b.1)).then(a.0.cmp(&b.0)))
        .map(|(k, _)| k as u32)
}

/// Calcule les communes depuis les références nationales (`z<zone>.bin`), les
/// lieux et les lieux des tiles.
/// Le nom, coupé à [`MAX_NOM`] octets sur une limite de caractère (aucun nom de commune
/// n'en approche).
fn borne(nom: &str) -> String {
    let mut n = MAX_NOM.min(nom.len());
    while !nom.is_char_boundary(n) {
        n -= 1;
    }
    nom[..n].to_owned()
}

pub fn calculer(nationaux: &[PathBuf], lieux: &[Lieu], tiles: &[LieuTile]) -> Res<Communes> {
    let cat = |n: &str| CATEGORIES.iter().position(|c| *c == n).map(|k| k as u8);
    let centrales: Vec<Centrale> = lieux
        .iter()
        .filter(|l| Some(l.categorie) == cat("cnpe") || Some(l.categorie) == cat("barrages"))
        .map(|l| Centrale { categorie: l.categorie, pos: l.pos, nom: l.nom.clone() })
        .collect();
    let eau = codes::PLACE_KINDS.iter().position(|k| *k == "Usine de production d'eau potable");
    let mairie = codes::PLACE_KINDS.iter().position(|k| *k == "Mairie");
    let mut usines: Vec<Usine> = tiles
        .iter()
        .filter(|t| eau == Some(usize::from(t.kind)))
        .map(|t| Usine { pos: t.pos, nom: t.nom.clone() })
        .collect();
    usines.sort_by(|a, b| (a.pos.tile, &a.nom).cmp(&(b.pos.tile, &b.nom)));
    usines.dedup_by(|a, b| a.pos == b.pos);
    // Mairies par commune : la première dans l'ordre des tiles (une zone
    // coupée par un bord de tile est lue deux fois, au même centre à peu près).
    let mut mairies: BTreeMap<u32, Pos> = BTreeMap::new();
    let mut ms: Vec<&LieuTile> = tiles.iter().filter(|t| mairie == Some(usize::from(t.kind))).collect();
    ms.sort_by_key(|t| (t.pos.tile, t.id));
    for t in ms {
        if let Some(c) = t.commune {
            mairies.entry(c).or_insert(t.pos);
        }
    }

    let mut communes: BTreeMap<u32, Commune> = BTreeMap::new();
    let pos_c: Vec<Pos> = centrales.iter().map(|c| c.pos).collect();
    let pos_u: Vec<Pos> = usines.iter().map(|u| u.pos).collect();
    for f in nationaux {
        let zone = zone_fichier(f)?;
        let n = national::lire(f)?;
        let codes_n: Vec<u32> = n.communes.iter().map(|c| codes::commune_code(&c.code)).collect();
        let polys: Vec<&[Polygone]> = n.communes.iter().map(|c| c.polys.as_slice()).collect();
        let paires = voisines(&polys);
        let mut vois: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for (a, b) in paires {
            let (ca, cb) = (codes_n[a], codes_n[b]);
            if ca != cb {
                vois.entry(ca).or_default().insert(cb);
                vois.entry(cb).or_default().insert(ca);
            }
        }
        // Métropole seule : l'outre-mer a l'électricité et l'eau d'office.
        let metropole = zone == 0;
        for (c, &code) in n.communes.iter().zip(&codes_n) {
            let m = mairies.get(&code).copied();
            let point = m.or_else(|| centre(&c.polys).and_then(|[x, y]| pos_zone(zone, x, y)));
            communes.entry(code).or_insert_with(|| Commune {
                code,
                nom: borne(&c.nom),
                mairie: m,
                centrale: point.filter(|_| metropole).and_then(|p| plus_proche(p, &pos_c)),
                usine: point.filter(|_| metropole).and_then(|p| plus_proche(p, &pos_u)),
                voisines: vois.get(&code).map(|v| v.iter().copied().collect()).unwrap_or_default(),
            });
        }
    }
    Communes::new(centrales, usines, communes.into_values().collect())
        .map_err(|_| "communes : bornes ou voisines invalides".into())
}

/// Écrit `communes.bin` ; rend l'empreinte (16 caractères hexadécimaux).
pub fn executer(nationaux: &[PathBuf], dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let l = lieux::calculer(dossiers)?;
    let c = calculer(nationaux, l.lieux.lieux(), &l.tiles)?;
    let b = c.encode(|x| crate::zst(x, 19).unwrap_or_default());
    if Communes::decode(&b).ok().as_ref() != Some(&c) {
        return Err("communes : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let (centrales, usines, c) = (c.centrales(), c.usines(), c.communes());
    let n = c.len();
    let avec = |f: fn(&Commune) -> bool| c.iter().filter(|x| f(x)).count();
    let paires: usize = c.iter().map(|x| x.voisines.len()).sum::<usize>() / 2;
    println!(
        "communes : {n} ({} avec mairie, {} sans voisine, {paires} paires de voisines), {} centrales ({} rattachant des communes), {} usines d'eau, {} octets, {:.1} s",
        avec(|x| x.mairie.is_some()),
        avec(|x| x.voisines.is_empty()),
        centrales.len(),
        c.iter().filter_map(|x| x.centrale).collect::<BTreeSet<_>>().len(),
        usines.len(),
        b.len(),
        t0.elapsed().as_secs_f64()
    );
    // Attendu : les îles sans pont.
    let seules: Vec<String> =
        c.iter().filter(|x| x.voisines.is_empty()).map(|x| codes::commune_insee(x.code)).collect();
    println!("communes sans voisine : {}", seules.join(" "));
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carre(x: f64, y: f64) -> Vec<Polygone> {
        vec![vec![vec![[x, y, 0.0], [x + 1.0, y, 0.0], [x + 1.0, y + 1.0, 0.0], [x, y + 1.0, 0.0]]]]
    }

    #[test]
    fn voisines_par_bord_commun() {
        // a | b en ligne, c sous a ; d touche b par un coin seulement.
        let (a, b, c, d) = (carre(0.0, 0.0), carre(1.0, 0.0), carre(0.0, -1.0), carre(2.0, 1.0));
        let v = voisines(&[&a, &b, &c, &d]);
        assert_eq!(v.into_iter().collect::<Vec<_>>(), vec![(0, 1), (0, 2)]);
    }

    #[test]
    fn plus_proche_dans_la_zone() {
        let p = |zone: u8, x: f64| pos_zone(zone, x, 6_800_000.0).unwrap_or_else(|| panic!());
        let cibles = [p(1, 400_000.0), p(0, 450_000.0), p(0, 420_000.0)];
        assert_eq!(plus_proche(p(0, 400_000.0), &cibles), Some(2));
        assert_eq!(plus_proche(p(1, 500_000.0), &cibles), Some(0));
        assert_eq!(plus_proche(p(2, 400_000.0), &cibles), None);
        let q = p(0, 401_234.5);
        assert_eq!((q.tile.zone_ix(), q.local), (401, [-265.5, -500.0]));
    }
}
