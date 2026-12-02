//! Lieux d'intérêt de la carte (`lieux.bin`, format de `beta1_common::lieux`),
//! pour le client (C-02, C-03) :
//!
//! - lieux **tirés des données** : les lieux des tiles (section `lieux`) des
//!   catégories tirées des données (mairies, ports, gares, aérodromes,
//!   hôpitaux, usines d'eau potable, dépôts d'hydrocarbures) ;
//! - **liste écrite à la main** (`sources/lieux.csv`) : FOB, CTM, CNPE,
//!   barrages, raffineries, bases et dépôts militaires, usines d'armement,
//!   poches de survivants. Un point d'une catégorie qui a son type dans les
//!   tiles (CNPE, barrages, militaire) est **recalé** sur le lieu de ce type le
//!   plus proche dans un rayon donné (emprise de la BD TOPO) ; plusieurs points
//!   recalés sur une même emprise n'en font qu'un, aux noms joints.
//!
//! Seules les tiles citées par le `lieux.csv` de chaque département sont
//! relues, une lecture par tile.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use beta1_common::geo::{Pos, TileId};
use beta1_common::geodesie::{self, Geo};
use beta1_common::lieux::{CATEGORIES, Lieu, Lieux, MAX_NOM};
use beta1_common::tile::sections::{self, Geometry};
use beta1_common::tile::{self, PACK_SIDE, SectionId, codes, pack_index_len};

use crate::erreur::{Contexte, Res};

/// Liste écrite à la main, compilée dans le binaire.
pub const MANUELS: &str = include_str!("../sources/lieux.csv");

fn categorie(nom: &str) -> Option<u8> {
    CATEGORIES.iter().position(|c| *c == nom).map(|k| k as u8)
}

/// Catégorie du jeu d'un lieu de tile tiré des données ; `None` : pas affiché.
/// Les CNPE, barrages et enceintes militaires viennent de la liste écrite à la
/// main : la BD TOPO y range aussi les petites centrales, les seuils et toutes
/// les emprises de la défense. Les pistes doubleraient leur aérodrome.
pub fn categorie_tile(kind: u8) -> Option<u8> {
    match codes::label(codes::PLACE_KINDS, kind)? {
        "Mairie" => categorie("mairies"),
        "Port" | "Gare maritime" => categorie("ports"),
        "Gare" => categorie("gares"),
        "Aérodrome" => categorie("aerien"),
        "Hôpital" => categorie("hopitaux"),
        "Usine de production d'eau potable" => categorie("eau"),
        "Dépôt d'hydrocarbures" => categorie("raffineries"),
        _ => None,
    }
}

/// Recalage d'un point de la liste : type de lieu des tiles et rayon (m).
fn recalage(categorie: u8) -> Option<(&'static str, f32)> {
    match *CATEGORIES.get(usize::from(categorie))? {
        "cnpe" => Some(("Centrale électrique (CNPE)", 2_000.0)),
        "barrages" => Some(("Barrage", 3_000.0)),
        // Les quartiers sont donnés par le centre de leur commune.
        "militaire" => Some(("Enceinte militaire", 5_000.0)),
        _ => None,
    }
}

/// Lieu lu dans une tile.
#[derive(Clone, Debug)]
pub struct LieuTile {
    /// Type ([`codes::PLACE_KINDS`]).
    pub kind: u8,
    /// Identifiant de la BD TOPO.
    pub id: u64,
    /// Nom.
    pub nom: String,
    /// Centre de l'emprise.
    pub pos: Pos,
    /// Commune à ce centre (code numérique), d'après la section `communes`.
    pub commune: Option<u32>,
}

/// Commune de la case de 2 m du point `local` d'une tile.
fn commune_en(c: &sections::Communes, local: [f32; 2]) -> Option<u32> {
    let case = |v: f32| (((v + 500.0) / 2.0).floor() as usize).min(sections::GRID - 1);
    let (a, b) = (case(local[0]), case(local[1]));
    let k = match (&c.map, &c.outside) {
        (Some(m), _) => usize::from(*m.get(b * sections::GRID + a)?),
        (None, Some(o)) if o.get(a, b) => return None,
        _ => 0,
    };
    c.fragments.get(k).map(|f| f.code)
}

/// Lieux écrits à la main : `categorie,zone,lat,lon,nom`.
pub fn manuels(csv: &str) -> Res<Vec<Lieu>> {
    let mut v = Vec::new();
    for (n, l) in csv.lines().enumerate().skip(1).filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#')) {
        let c: Vec<&str> = l.splitn(5, ',').collect();
        let [cat, zone, lat, lon, nom] = c[..] else { return Err(format!("lieux.csv:{} : 5 champs", n + 1).into()) };
        let categorie = categorie(cat).ctx(format!("lieux.csv:{} : catégorie {cat}", n + 1))?;
        let g = Geo { lat: lat.parse().ctx("latitude")?, lon: lon.parse().ctx("longitude")? };
        let pos = geodesie::dans_zone(zone.parse().ctx("zone")?, g).ctx(format!("lieux.csv:{} : hors zone", n + 1))?;
        v.push(Lieu { categorie, pos, nom: nom.to_owned() });
    }
    Ok(v)
}

/// Noms joints par « , », coupés à [`MAX_NOM`] octets.
fn joindre(noms: &[String]) -> String {
    let mut s = String::new();
    for n in noms {
        let sep = if s.is_empty() { "" } else { ", " };
        if s.len() + sep.len() + n.len() > MAX_NOM {
            break;
        }
        s.push_str(sep);
        s.push_str(n);
    }
    s
}

/// Recale les lieux écrits à la main sur les lieux des tiles ; rend les lieux
/// et les points à recaler qui ne l'ont pas été.
pub fn recaler(manuels: Vec<Lieu>, tiles: &[LieuTile]) -> (Vec<Lieu>, Vec<Lieu>) {
    let mut out = Vec::new();
    let mut seuls = Vec::new();
    // (catégorie, identifiant BD TOPO) → (position, noms).
    let mut recales: BTreeMap<(u8, u64), (Pos, Vec<String>)> = BTreeMap::new();
    for l in manuels {
        let Some((type_, rayon)) = recalage(l.categorie) else {
            out.push(l);
            continue;
        };
        let proche = tiles
            .iter()
            .filter(|t| codes::label(codes::PLACE_KINDS, t.kind) == Some(type_))
            .map(|t| (l.pos.distance(t.pos), t))
            .filter(|(d, _)| *d <= rayon)
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
        match proche {
            Some((_, t)) => recales.entry((l.categorie, t.id)).or_insert_with(|| (t.pos, Vec::new())).1.push(l.nom),
            None => {
                seuls.push(l.clone());
                out.push(l);
            }
        }
    }
    for ((categorie, _), (pos, noms)) in recales {
        out.push(Lieu { categorie, pos, nom: joindre(&noms) });
    }
    (out, seuls)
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

/// Lieux des tiles citées d'un département, de tout type.
fn departement(dossier: &Path) -> Res<Vec<LieuTile>> {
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
            let communes = match tuile.section(SectionId::Communes).map_err(|_| "section communes illisible")? {
                Some(c) => Some(sections::communes(&c).map_err(|_| "section communes invalide")?),
                None => None,
            };
            for p in sections::places(&s).map_err(|_| "section lieux invalide")? {
                if let Some(c) = centre(&p.geometry) {
                    out.push(LieuTile {
                        kind: p.kind,
                        id: p.id,
                        nom: p.name.clone(),
                        pos: Pos { tile: id, local: c }.normalized(),
                        commune: communes.as_ref().and_then(|x| commune_en(x, c)),
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Lieux calculés.
pub struct Calcul {
    /// Lieux de la carte.
    pub lieux: Lieux,
    /// Lieux lus dans les tiles, de tout type.
    pub tiles: Vec<LieuTile>,
    /// Points écrits à la main à recaler qui ne l'ont pas été.
    pub seuls: Vec<Lieu>,
}

/// Lieux des départements `dossiers` et de la liste écrite à la main.
pub fn calculer(dossiers: &[PathBuf]) -> Res<Calcul> {
    let mut tiles = Vec::new();
    for d in dossiers {
        tiles.extend(departement(d)?);
    }
    let (mut v, seuls) = recaler(manuels(MANUELS)?, &tiles);
    v.extend(
        tiles.iter().filter_map(|t| Some(Lieu { categorie: categorie_tile(t.kind)?, pos: t.pos, nom: t.nom.clone() })),
    );
    let lieux = Lieux::new(v).map_err(|_| "lieux : catégorie, nom ou nombre invalide")?;
    Ok(Calcul { lieux, tiles, seuls })
}

/// Lieux des départements `dossiers` et de la liste écrite à la main, écrits
/// dans `sortie` ; rend l'empreinte (16 caractères hexadécimaux).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let Calcul { lieux: x, tiles, seuls } = calculer(dossiers)?;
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
    // Hors des départements lus, c'est attendu ; dedans (à 2 tiles au plus
    // d'une tile lue), chaque nom signale un point à corriger dans
    // `sources/lieux.csv`.
    let lues: BTreeSet<_> = tiles.iter().map(|t| t.pos.tile).collect();
    let dedans: Vec<&str> = seuls
        .iter()
        .filter(|l| {
            let t = l.pos.tile;
            (-2..=2).any(|dx| (-2..=2).any(|dy| lues.contains(&TileId { ix: t.ix + dx, iy: t.iy + dy })))
        })
        .map(|l| l.nom.as_str())
        .collect();
    println!(
        "lieux : {} points écrits à la main non recalés, dont {} dans les départements lus{}{}",
        seuls.len(),
        dedans.len(),
        if dedans.is_empty() { "" } else { " : " },
        dedans.join(" ; ")
    );
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuile(kind: &str, id: u64, pos: Pos) -> LieuTile {
        let kind = codes::PLACE_KINDS.iter().position(|k| *k == kind).unwrap_or(usize::MAX) as u8;
        LieuTile { kind, id, nom: format!("t{id}"), pos, commune: None }
    }

    #[test]
    fn liste_ecrite_a_la_main() {
        let v = manuels(MANUELS).unwrap_or_else(|e| panic!("{e}"));
        let fob = v.iter().find(|l| l.nom == "FOB Ouessant").unwrap_or_else(|| panic!());
        assert_eq!((fob.pos.tile.zone_ix(), fob.pos.tile.iy), (102, 6847));
        let compte = |c: &str| v.iter().filter(|l| Some(l.categorie) == categorie(c)).count();
        assert_eq!(compte("survivants"), 3);
        assert_eq!(compte("cnpe"), 18);
        assert_eq!(compte("barrages"), 10);
        assert_eq!(compte("raffineries"), 7);
        assert_eq!(categorie_tile(0), categorie("mairies"));
        assert_eq!(categorie_tile(1), None);
        assert!(manuels("x\nlune,0,0,0,a").is_err());
    }

    #[test]
    fn recalage_et_fusion() {
        let p = |x: f32| Pos::new(400, 6800, x, 0.0).normalized();
        let militaire = categorie("militaire").unwrap_or(0);
        let raffinerie = categorie("raffineries").unwrap_or(0);
        let m = |nom: &str, x: f32| Lieu { categorie: militaire, pos: p(x), nom: nom.into() };
        let tiles = vec![tuile("Enceinte militaire", 7, p(3_000.0)), tuile("Mairie", 8, p(0.0))];
        let manuels = vec![
            m("1er RA", 0.0),
            m("2e RA", 1_000.0),
            m("loin", -6_000.0),
            Lieu { categorie: raffinerie, pos: p(0.0), nom: "Raffinerie".into() },
        ];
        let (v, seuls) = recaler(manuels, &tiles);
        assert_eq!(seuls.iter().map(|l| l.nom.as_str()).collect::<Vec<_>>(), ["loin"]);
        assert_eq!(v.len(), 3);
        let fusion = v.iter().find(|l| l.nom == "1er RA, 2e RA").unwrap_or_else(|| panic!());
        assert!(fusion.pos.distance(p(3_000.0)) < 0.01);
        // Une raffinerie n'est jamais recalée.
        assert!(v.iter().any(|l| l.categorie == raffinerie && l.pos.distance(p(0.0)) < 0.01));
        assert_eq!(joindre(&["a".repeat(150), "b".repeat(60)]), "a".repeat(150));
    }
}
