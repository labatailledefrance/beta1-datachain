//! Tiles traitées par la chaîne, et objets rangés par tile d'après leur boîte englobante.
//!
//! Analogie : l'index d'une table. On cherche ce qui est près d'un objet dans les seules tiles
//! qu'il touche, jamais dans le département entier.

use std::collections::HashMap;

use crate::geo::TileId;
use crate::gpkg::{Ligne, Polygone};

/// Les tiles traitées : celles du département et leur halo.
pub struct Monde {
    pub tiles: Vec<TileId>,
    pub pos: HashMap<TileId, usize>,
    pub propre: Vec<bool>,
    pub dist_cote_km: Vec<f32>,
    /// Par tile : cases de 100 m hors commune et à l'étranger (10 × 10 bits).
    pub etranger: Vec<[bool; 100]>,
}

impl Monde {
    pub fn n(&self) -> usize {
        self.tiles.len()
    }
}

/// Tiles que touche une boîte élargie de `marge` (m).
pub fn tiles_de(b: [f64; 4], marge: f64) -> impl Iterator<Item = TileId> {
    let (tx0, tx1) = (((b[0] - marge) / 1000.0).floor() as i32, ((b[2] + marge) / 1000.0).floor() as i32);
    let (ty0, ty1) = (((b[1] - marge) / 1000.0).floor() as i32, ((b[3] + marge) / 1000.0).floor() as i32);
    (ty0..=ty1).flat_map(move |iy| (tx0..=tx1).map(move |ix| TileId { ix, iy }))
}

/// Boîte de polygones.
pub fn bbox_polys(ps: &[Polygone]) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for p in ps {
        for a in p {
            for v in a {
                b = [b[0].min(v[0]), b[1].min(v[1]), b[2].max(v[0]), b[3].max(v[1])];
            }
        }
    }
    b
}

/// Boîte d'une ligne.
pub fn bbox_ligne(l: &Ligne) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for v in l {
        b = [b[0].min(v[0]), b[1].min(v[1]), b[2].max(v[0]), b[3].max(v[1])];
    }
    b
}

/// Objets (indices de 0 à `n`) de chaque tile traitée que touche leur boîte, élargie de `marge`
/// (m) ; une boîte vide n'est rangée nulle part.
pub fn ranger(m: &Monde, n: usize, marge: f64, bbox: impl Fn(usize) -> [f64; 4]) -> Vec<Vec<u32>> {
    let mut l = vec![Vec::new(); m.n()];
    for k in 0..n {
        let b = bbox(k);
        if b[0] > b[2] {
            continue;
        }
        for t in tiles_de(b, marge) {
            if let Some(&i) = m.pos.get(&t) {
                l[i].push(k as u32);
            }
        }
    }
    l
}
