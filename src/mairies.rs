//! Mairies de remplacement (mairies.md) : une commune dont la BD TOPO ne donne pas la mairie
//! a pour mairie son **plus grand bâtiment**, public ou privé.
//!
//! Ce sont une vingtaine de petites communes, et les arrondissements dont la mairie est chez un
//! voisin (Paris Centre, les mairies de secteur de Marseille). Cherché dans les tiles déjà
//! écrites, celles que touche l'étendue de la commune.
//! Un village sans bâtiment (villages détruits de la Meuse) reste sans mairie.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use beta1_common::geo::{Pos, TILE_SIZE};
use beta1_common::tile::sections::{self, Polygon};
use beta1_common::tile::{SectionId, codes};
use rayon::prelude::*;

use crate::erreur::{Contexte, Res};
use crate::gpkg::Polygone;
use crate::{national, tuile};

/// Un bâtiment qui tient lieu de mairie.
#[derive(Clone, Debug, PartialEq)]
pub struct Remplacante {
    /// Commune.
    pub commune: u32,
    /// Bâtiment de la BD TOPO.
    pub batiment: u64,
    /// « Mairie de … ».
    pub nom: String,
    /// Centre du bâtiment.
    pub pos: Pos,
}

/// Une commune sans mairie, là où chercher.
struct Cherchee {
    zone: u8,
    nom: String,
    /// Tiles que touche son étendue (ix dans la zone, iy).
    tiles: Vec<(i32, i32)>,
}

/// Un bâtiment : emprise au sol (m²), identifiant, centre.
type Candidat = (f64, u64, Pos);

/// Le plus grand, puis le plus petit identifiant.
fn meilleur(a: Candidat, b: Candidat) -> Candidat {
    if a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)).is_ge() { a } else { b }
}

/// Aire (m²) et centre d'une emprise : ses contours, sans leurs cours.
fn emprise(polygones: &[Polygon]) -> Option<(f64, [f32; 2])> {
    let (mut aire, mut x, mut y) = (0.0, 0.0, 0.0);
    for contour in polygones.iter().filter_map(|p| p.first()) {
        let p = |k: usize| contour[k % contour.len()].map(f64::from);
        // Une face peut tourner dans un sens ou dans l'autre.
        let (mut a, mut cx, mut cy) = (0.0, 0.0, 0.0);
        for k in 0..contour.len() {
            let ([ax, ay], [bx, by]) = (p(k), p(k + 1));
            let croix = (ax * by - bx * ay) / 2.0;
            a += croix;
            cx += (ax + bx) / 3.0 * croix;
            cy += (ay + by) / 3.0 * croix;
        }
        let sens = a.signum();
        aire += a * sens;
        x += cx * sens;
        y += cy * sens;
    }
    (aire > 0.0).then(|| (aire, [(x / aire) as f32, (y / aire) as f32]))
}

/// Tiles que touche l'étendue de ces polygones (m, projection de la zone).
fn etendue(polys: &[Polygone]) -> Vec<(i32, i32)> {
    let t = f64::from(TILE_SIZE);
    let bornes = |k: usize| {
        let v = polys.iter().flatten().flatten().map(|p| p[k]);
        let (a, b) = v.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
        (a / t).floor() as i32..=(b / t).floor() as i32
    };
    if polys.iter().flatten().flatten().next().is_none() {
        return Vec::new();
    }
    let lignes = bornes(1);
    bornes(0).flat_map(|ix| lignes.clone().map(move |iy| (ix, iy))).collect()
}

/// Communes des départements produits (leur `communes.csv`) : une commune du département voisin, dont on ne lirait
/// que quelques maisons, n'y est pas.
fn produites(dossiers: &[PathBuf]) -> Res<BTreeSet<u32>> {
    let mut out = BTreeSet::new();
    for d in dossiers {
        let f = d.join("communes.csv");
        let texte = std::fs::read_to_string(&f).ctx(f.display())?;
        out.extend(texte.lines().skip(1).filter_map(|l| Some(codes::commune_code(l.split_once(',')?.0))));
    }
    Ok(out)
}

/// Communes à qui chercher une mairie : produites, et pas dans `avec`.
fn cherchees(nationaux: &[PathBuf], dossiers: &[PathBuf], avec: &BTreeSet<u32>) -> Res<BTreeMap<u32, Cherchee>> {
    let produites = produites(dossiers)?;
    let mut out = BTreeMap::new();
    for f in nationaux {
        let zone = national::zone(f)?;
        for c in national::lire(f)?.communes {
            let code = codes::commune_code(&c.code);
            if produites.contains(&code) && !avec.contains(&code) {
                out.entry(code).or_insert_with(|| Cherchee { zone, nom: c.nom, tiles: etendue(&c.polys) });
            }
        }
    }
    Ok(out)
}

/// Le plus grand bâtiment de chaque commune de `cherchees` dans les tiles d'un département.
fn departement(dossier: &Path, cherchees: &BTreeMap<u32, Cherchee>) -> Res<BTreeMap<u32, Candidat>> {
    let voulues: BTreeSet<(i32, i32)> = cherchees.values().flat_map(|c| c.tiles.iter().copied()).collect();
    let mut out: BTreeMap<u32, Candidat> = BTreeMap::new();
    tuile::parcourir(dossier, &voulues, |id, t| {
        let Some(c) = t.section(SectionId::Communes).map_err(|_| "section communes illisible")? else { return Ok(()) };
        let communes = sections::communes(&c).map_err(|_| "section communes invalide")?;
        // Deux zones ont des tiles de mêmes indices.
        let ici = |code: u32| cherchees.get(&code).is_some_and(|c| c.zone == id.zone());
        if !communes.fragments.iter().any(|f| ici(f.code)) {
            return Ok(());
        }
        let Some(b) = t.section(SectionId::Buildings).map_err(|_| "section bâtiments illisible")? else {
            return Ok(());
        };
        for b in sections::buildings(&b).map_err(|_| "section bâtiments invalide")? {
            let Some((aire, centre)) = emprise(&b.polygons) else { continue };
            let Some(code) = communes.code_en(centre).filter(|c| ici(*c)) else { continue };
            let candidat = (aire, b.id, Pos { tile: id, local: centre }.normalized());
            out.entry(code).and_modify(|a| *a = meilleur(*a, candidat)).or_insert(candidat);
        }
        Ok(())
    })?;
    Ok(out)
}

/// « Mairie de Brest », « Mairie d'Ouessant », « Mairie du Havre ».
fn nommer(commune: &str) -> String {
    let de = match commune {
        c if c.starts_with("Le ") => format!("du {}", &c[3..]),
        c if c.starts_with("Les ") => format!("des {}", &c[4..]),
        c if c.starts_with("La ") => format!("de la {}", &c[3..]),
        c if c.starts_with("L'") => format!("de l'{}", &c[2..]),
        c if c.starts_with(['A', 'E', 'I', 'O', 'U', 'Y', 'É', 'È', 'Ê', 'Î', 'Â', 'Œ']) => format!("d'{c}"),
        c => format!("de {c}"),
    };
    format!("Mairie {de}")
}

/// Mairies des communes qui ne sont pas dans `avec`, par code de commune.
pub fn remplacantes(nationaux: &[PathBuf], dossiers: &[PathBuf], avec: &BTreeSet<u32>) -> Res<Vec<Remplacante>> {
    let cherchees = cherchees(nationaux, dossiers, avec)?;
    let parts: Vec<Res<BTreeMap<u32, Candidat>>> = dossiers.par_iter().map(|d| departement(d, &cherchees)).collect();
    let mut trouvees: BTreeMap<u32, Candidat> = BTreeMap::new();
    for part in parts {
        for (code, c) in part? {
            trouvees.entry(code).and_modify(|a| *a = meilleur(*a, c)).or_insert(c);
        }
    }
    println!("mairies : {} communes sans mairie, {} y ont leur plus grand bâtiment", cherchees.len(), trouvees.len());
    Ok(cherchees
        .iter()
        .filter_map(|(code, c)| {
            let &(_, batiment, pos) = trouvees.get(code)?;
            Some(Remplacante { commune: *code, batiment, nom: nommer(&c.nom), pos })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carre(x: f32, y: f32, cote: f32) -> Vec<[f32; 2]> {
        vec![[x, y], [x + cote, y], [x + cote, y + cote], [x, y + cote]]
    }

    #[test]
    fn emprise_et_centre() {
        // Deux corps de bâtiment, l'un tourné à l'envers.
        let mut envers = carre(20.0, 0.0, 10.0);
        envers.reverse();
        let (aire, centre) = emprise(&[vec![carre(0.0, 0.0, 10.0)], vec![envers]]).unwrap_or_else(|| panic!());
        assert_eq!((aire, centre), (200.0, [15.0, 5.0]));
        assert_eq!(emprise(&[vec![vec![[1.0, 1.0], [2.0, 2.0]]]]), None);
        assert_eq!(emprise(&[]), None);
    }

    #[test]
    fn le_plus_grand_puis_le_premier() {
        let c = |aire, id| (aire, id, Pos::new(400, 6800, 0.0, 0.0));
        assert_eq!(meilleur(c(10.0, 4), c(20.0, 9)).1, 9);
        assert_eq!(meilleur(c(20.0, 4), c(10.0, 9)).1, 4);
        // À égalité, le même quel que soit l'ordre des départements.
        assert_eq!((meilleur(c(10.0, 4), c(10.0, 9)).1, meilleur(c(10.0, 9), c(10.0, 4)).1), (4, 4));
    }

    #[test]
    fn tiles_de_l_etendue() {
        let commune = |x: f64, y: f64| vec![vec![[x, y, 0.0], [x + 1_500.0, y, 0.0], [x, y + 100.0, 0.0]]];
        assert_eq!(etendue(&[commune(400_200.0, 6_800_950.0)]), [(400, 6800), (400, 6801), (401, 6800), (401, 6801)]);
        assert!(etendue(&[]).is_empty());
    }

    #[test]
    fn noms() {
        for (commune, nom) in [
            ("Suzan", "Mairie de Suzan"),
            ("Le Malzieu-Forain", "Mairie du Malzieu-Forain"),
            ("Les Ulis", "Mairie des Ulis"),
            ("La Rochelle", "Mairie de la Rochelle"),
            ("L'Haÿ-les-Roses", "Mairie de l'Haÿ-les-Roses"),
            ("Ouessant", "Mairie d'Ouessant"),
            ("Paris 2e Arrondissement", "Mairie de Paris 2e Arrondissement"),
        ] {
            assert_eq!(nommer(commune), nom);
        }
    }
}
