//! Tabliers des ponts et eau dessous (C-09, B-05, porté de P-28).
//!
//! Le client dessine un pont **entier, une fois**, d'après son identifiant : chaque tile qu'il
//! touche le reçoit avec l'axe entier des tronçons de route et des voies ferrées qu'il porte
//! ([`Tablier`]).
//!
//! La BD TOPO troue les surfaces d'eau sous l'emprise des ponts, et la limite des communes y
//! passe parfois sur le tablier : l'occupation y voyait de la terre (une bande claire sous les
//! grands ponts). La chaîne coupe l'emprise en travers tous les mètres ([`Coupe`]) ; où l'un
//! des deux côtés de la coupe est de l'eau, la coupe en prend la classe. Cette eau ne sert
//! qu'à l'affichage : sous un pont debout, le passage reste celui de la terre
//! (`beta1_common::tile::passage::P_TABLIER`).

use beta1_common::tile::codes::DECK_RAILWAY;

use crate::gpkg::{Geom, Ligne};
use crate::raster::Fenetre;

/// Pas des coupes le long du pont (m).
const PAS: f64 = 1.0;
/// Les côtés d'une coupe sont pris à tant au-delà de l'emprise (m).
const COTE: f64 = 4.0;
/// L'eau déborde de l'emprise de tant de part et d'autre (m) : la règle du centre de case
/// laisserait sinon un liseré de terre au bord de la surface d'eau trouée.
const DEBORD: f64 = 1.0;
/// Demi-largeur d'un tablier tiré d'un tronçon de largeur inconnue, et de chaque voie d'un
/// tablier ferroviaire (m).
const DEMI_DEFAUT: f64 = 2.5;

/// Tablier d'un pont : un tronçon porté (route ou voie ferrée), son axe entier.
#[derive(Clone, Debug, PartialEq)]
pub struct Tablier {
    pub route: u64,
    /// Nature du tronçon de route, ou `DECK_RAILWAY`.
    pub nature: u8,
    /// Largeur de chaussée (dm, 0 : inconnue) ; d'une voie ferrée, son nombre de voies.
    pub largeur_dm: u16,
    pub ligne: Ligne,
}

impl Tablier {
    /// Demi-largeur (m), pour l'eau dessous.
    fn demi(&self) -> f64 {
        match (self.nature, self.largeur_dm) {
            (DECK_RAILWAY, voies) => DEMI_DEFAUT * f64::from(voies.max(1)),
            (_, 0) => DEMI_DEFAUT,
            (_, dm) => f64::from(dm) / 20.0,
        }
    }
}

/// Coupe en travers d'un pont, au-dessus de l'eau : de `de` à `a` (m) le long de `t`
/// (unitaire) depuis `c` ; `bits` : l'eau de l'occupation (eau douce, salée, mer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coupe {
    pub c: [f64; 2],
    pub t: [f64; 2],
    pub de: f64,
    pub a: f64,
    pub bits: u8,
}

/// Axe principal d'un anneau : centre, direction de la longueur, étendue le long de l'axe.
fn axe_principal(ext: &[[f64; 3]]) -> ([f64; 2], [f64; 2], [f64; 2]) {
    let n = ext.len() as f64;
    let c = ext.iter().fold([0.0f64; 2], |a, q| [a[0] + q[0] / n, a[1] + q[1] / n]);
    let (mut sxx, mut syy, mut sxy) = (0.0f64, 0.0f64, 0.0f64);
    for q in ext {
        let (x, y) = (q[0] - c[0], q[1] - c[1]);
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
    }
    let ang = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let axe = [ang.cos(), ang.sin()];
    let mut a = [f64::MAX, f64::MIN];
    for q in ext {
        let p = (q[0] - c[0]) * axe[0] + (q[1] - c[1]) * axe[1];
        a = [a[0].min(p), a[1].max(p)];
    }
    (c, axe, a)
}

/// Abscisses (le long de `t`, depuis `o`) où la droite (o, t) coupe les anneaux.
fn traversees(anneaux: &[Ligne], o: [f64; 2], t: [f64; 2]) -> Vec<f64> {
    let mut out = Vec::new();
    for anneau in anneaux {
        let k = anneau.len();
        for i in 0..k {
            let (p, q) = (anneau[i], anneau[(i + 1) % k]);
            // o + s·t = p + u·(q − p), u dans [0, 1[.
            let (ex, ey) = (q[0] - p[0], q[1] - p[1]);
            let det = t[0] * (-ey) - t[1] * (-ex);
            if det.abs() < 1e-12 {
                continue;
            }
            let (wx, wy) = (p[0] - o[0], p[1] - o[1]);
            let s = (wx * (-ey) - wy * (-ex)) / det;
            let u = (t[0] * wy - t[1] * wx) / det;
            if (0.0..1.0).contains(&u) {
                out.push(s);
            }
        }
    }
    out
}

/// Coupes au-dessus de l'eau d'un pont : en travers de chaque polygone de son emprise (selon
/// son axe principal) ; sans emprise surfacique, en travers de ses tabliers. `eau_en` donne
/// l'eau d'un point (bits de l'occupation, 0 sur la terre).
pub fn coupes(geom: &Geom, tabliers: &[Tablier], eau_en: impl Fn([f64; 2]) -> u8) -> Vec<Coupe> {
    let mut out = Vec::new();
    let mut pousser = |c: [f64; 2], t: [f64; 2], de: f64, a: f64| {
        let cote = |s: f64| [c[0] + t[0] * s, c[1] + t[1] * s];
        let bits = match eau_en(cote(de - COTE)) {
            0 => eau_en(cote(a + COTE)),
            b => b,
        };
        if bits != 0 {
            out.push(Coupe { c, t, de: de - DEBORD, a: a + DEBORD, bits });
        }
    };
    match geom {
        Geom::Polygones(ps) => {
            for p in ps {
                let Some(ext) = p.first().filter(|e| e.len() >= 3) else { continue };
                let (c, axe, a) = axe_principal(ext);
                let t = [-axe[1], axe[0]];
                let mut da = a[0];
                while da <= a[1] {
                    let o = [c[0] + axe[0] * da, c[1] + axe[1] * da];
                    let ts = traversees(p, o, t);
                    if ts.len() >= 2 {
                        let (de, fin) = ts.iter().fold((f64::MAX, f64::MIN), |m, &s| (m.0.min(s), m.1.max(s)));
                        pousser(o, t, de, fin);
                    }
                    da += PAS;
                }
            }
        }
        _ => {
            for tb in tabliers {
                let demi = tb.demi();
                for w in tb.ligne.windows(2) {
                    let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
                    let d = dx.hypot(dy);
                    if d <= 0.0 {
                        continue;
                    }
                    let t = [-dy / d, dx / d];
                    let mut s = 0.0;
                    while s < d {
                        pousser([w[0][0] + dx * s / d, w[0][1] + dy * s / d], t, -demi, demi);
                        s += PAS;
                    }
                }
            }
        }
    }
    out
}

/// Boîte d'un pont : son emprise et ses tabliers.
pub fn boite(geom: &Geom, tabliers: &[Tablier]) -> [f64; 4] {
    let mut b = geom.bbox();
    for p in tabliers.iter().flat_map(|t| t.ligne.iter()) {
        b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
    }
    b
}

/// Cases de la fenêtre à 2 m couvertes par les coupes : `f(i, j, bits)`, une fois par coupe
/// et par case (une case peut revenir d'une coupe à l'autre).
pub fn rasteriser(coupes: &[Coupe], w: Fenetre, mut f: impl FnMut(usize, usize, u8)) {
    let mut vues: Vec<(usize, usize)> = Vec::new();
    for c in coupes {
        vues.clear();
        let mut s = c.de;
        while s <= c.a {
            let (x, y) = (c.c[0] + c.t[0] * s, c.c[1] + c.t[1] * s);
            let (i, j) = (((x - w.x0) / w.res).floor(), ((y - w.y0) / w.res).floor());
            if i >= 0.0 && j >= 0.0 && (i as usize) < w.nx && (j as usize) < w.ny {
                let k = (i as usize, j as usize);
                if !vues.contains(&k) {
                    vues.push(k);
                    f(k.0, k.1, c.bits);
                }
            }
            s += w.res / 4.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un pont rectangulaire de 100 × 10 m, est-ouest, au-dessus d'une rivière qui coule
    /// entre x = 20 et x = 80 (eau douce, bit 16) : l'eau de x = 20 à 80, de y = −6 à 6.
    #[test]
    fn coupes_au_dessus_de_la_riviere() {
        let emprise = vec![vec![[0.0, -5.0, 0.0], [100.0, -5.0, 0.0], [100.0, 5.0, 0.0], [0.0, 5.0, 0.0]]];
        let eau = |p: [f64; 2]| if (20.0..80.0).contains(&p[0]) { 16 } else { 0 };
        let cs = coupes(&Geom::Polygones(vec![emprise]), &[], eau);
        assert!((58..=62).contains(&cs.len()), "{}", cs.len());
        assert!(cs.iter().all(|c| (19.0..81.0).contains(&c.c[0]) && c.bits == 16));
        assert!(cs.iter().all(|c| (c.a - c.de - 12.0).abs() < 1e-9), "10 m d'emprise, 1 m de débord");
        // Rastérisé dans une fenêtre de 2 m : les cases de x = 20 à 80, y = -6 à 6.
        let w = Fenetre { x0: -500.0, y0: -500.0, res: 2.0, nx: 500, ny: 500 };
        let mut cases = std::collections::BTreeSet::new();
        rasteriser(&cs, w, |i, j, b| {
            assert_eq!(b, 16);
            cases.insert((i, j));
        });
        let (is, js): (Vec<usize>, Vec<usize>) = cases.iter().copied().unzip();
        assert_eq!((is.iter().min(), is.iter().max()), (Some(&260), Some(&289)));
        assert_eq!((js.iter().min(), js.iter().max()), (Some(&247), Some(&253)));
        // Sur la terre ferme : aucune coupe.
        assert!(
            coupes(&Geom::Polygones(vec![vec![vec![[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [5.0, 5.0, 0.0]]]]), &[], |_| 0)
                .is_empty()
        );
    }

    #[test]
    fn coupes_d_un_tablier_sans_emprise() {
        let tb = Tablier { route: 7, nature: 2, largeur_dm: 60, ligne: vec![[0.0, 0.0, 30.0], [0.0, 10.0, 30.0]] };
        let cs = coupes(&Geom::Vide, &[tb], |_| 64);
        assert_eq!(cs.len(), 10);
        assert!(cs.iter().all(|c| c.bits == 64 && (c.de + 4.0).abs() < 1e-9 && (c.a - 4.0).abs() < 1e-9));
        // Deux voies ferrées : 5 m de part et d'autre de l'axe, et le débord.
        let voie =
            Tablier { route: 8, nature: DECK_RAILWAY, largeur_dm: 2, ligne: vec![[0.0, 0.0, 30.0], [0.0, 10.0, 30.0]] };
        let cs = coupes(&Geom::Vide, &[voie], |_| 64);
        assert!(cs.iter().all(|c| (c.de + 6.0).abs() < 1e-9 && (c.a - 6.0).abs() < 1e-9));
    }
}
