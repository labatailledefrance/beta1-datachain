//! La chaîne : données brutes d'un département → paquets de tiles de 1 km.
//!
//! Étapes (chacune chronométrée, mémoire relevée) :
//!
//! 1. **lecture** de la BD TOPO (couches en parallèle) ;
//! 2. **inventaire** : quelles tiles appartiennent au département (centre dans
//!    une de ses communes, ou en mer à moins de 30 km de sa côte la plus
//!    proche), et le **halo** d'une tile autour, pris dans la zone tampon de
//!    l'extraction IGN, qui sert aux raccords ;
//! 3. **population** : carreaux INSEE → habitants par bâtiment ;
//! 4. **répartition** des objets par tile (boîtes englobantes), découpage des
//!    routes aux bords, ponts, lieux, mairies ;
//! 5. **relief** en flux depuis l'archive 7z ;
//! 6. **passe 1** par tile, en parallèle : bâti 1 m, franchissable 2 m,
//!    occupation, communes, composantes de la zone, encodage des couches ;
//! 7. **fusion** de la zone accessible (union-find sur les bords) ;
//! 8. **passe 2** par tile : zone, cours fermées et passages, relief raccordé,
//!    assemblage et empreinte ;
//! 9. **écriture** des paquets, puis des rapports ([`crate::rapports`] : communes,
//!    tiles, relief, étapes, contrôles, lieux).
//!
//! Déterminisme : aucune étape ne dépend de l'ordre d'exécution des tâches.
//! Les phases parallèles ne travaillent que sur leur tile, à partir de listes
//! triées ; les étapes globales (fusion, population, mairies) parcourent des
//! structures triées.

use crate::erreur::{Contexte, Res};
use crate::geo::{Laea2L93, TileId};
use crate::gpkg::{Geom, Ligne, Polygone, dans_poly, longueur};
use crate::marquage::{self, Marquage};
use crate::mesure::{Etapes, ms};
use crate::objets::{self, Batiment, Donnees};
use crate::raster::{self, Bitmap, Fenetre};
use crate::tabliers::{self, Coupe, Tablier};
use crate::tuile::{self, Ecrivain, Entete, Sec, Section, q};
use crate::zone;
use crate::{depot, emprise, portes, rapports};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct Params {
    pub gpkg: PathBuf,
    pub dept: String,
    pub sortie: PathBuf,
    pub zone: u8,
    pub relief: Option<PathBuf>,
    pub national: Option<PathBuf>,
    pub insee200: Option<PathBuf>,
    pub insee1k: Option<PathBuf>,
    pub relief_q: i32,
    pub niveau: i32,
    pub murs: bool,
    pub cour_min: u32,
    pub passage_max: u32,
    pub essai: Vec<TileId>,
    pub mer_km: f64,
    pub etiquette: String,
}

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

/// Code INSEE en entier : « 50129 » → 50129 ; Corse « 2A004 » → 1 000 004,
/// « 2B033 » → 1 100 033.
pub use beta1_common::tile::codes::commune_code as code_num;

// ------------------------------------------------------------ 2. Inventaire

pub fn inventaire(d: &Donnees, cotes: &[Ligne], p: &Params) -> Res<Monde> {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for c in d.communes.iter().filter(|c| c.dept == p.dept) {
        let bb = Geom::Polygones(c.polys.clone()).bbox();
        b = [b[0].min(bb[0]), b[1].min(bb[1]), b[2].max(bb[2]), b[3].max(bb[3])];
    }
    // Les communes des voisins jusqu'à mer_km de plus : le plus proche décide.
    // La terre d'un voisin à mer_km d'une tile de mer doit être vue : sinon,
    // deux départements réclament la même tile (Chausey, 2026-11-26).
    let marge = 2.0 * p.mer_km * 1000.0 + 2000.0;
    let (x0, y0) = (((b[0] - marge) / 1000.0).floor() * 1000.0, ((b[1] - marge) / 1000.0).floor() * 1000.0);
    let (x1, y1) = (((b[2] + marge) / 1000.0).ceil() * 1000.0, ((b[3] + marge) / 1000.0).ceil() * 1000.0);
    let res = 100.0;
    let (nx, ny) = (((x1 - x0) / res) as usize, ((y1 - y0) / res) as usize);
    let depts: Vec<String> = d.communes.iter().map(|c| c.dept.clone()).collect::<BTreeSet<_>>().into_iter().collect();
    let mut lab = vec![u8::MAX; nx * ny];
    let w = Fenetre { x0, y0, res, nx, ny };
    let rang: BTreeMap<&str, u8> = depts.iter().enumerate().map(|(k, d)| (d.as_str(), k as u8)).collect();
    for c in &d.communes {
        let k = rang.get(c.dept.as_str()).copied().unwrap_or(u8::MAX);
        for poly in &c.polys {
            raster::polygone(w, poly, |i, j| lab[j * nx + i] = k);
        }
    }
    // Terre proche du trait de côte (300 m) : de là se propage la mer ; du
    // reste de la limite des communes se propage l'étranger.
    let mut cote = vec![false; nx * ny];
    for l in cotes {
        raster::ligne(w, l, 300.0, |i, j| cote[j * nx + i] = true);
    }
    // Distance à la terre la plus proche (chanfrein 1 / √2, deux passes),
    // avec l'étiquette du département le plus proche.
    let mut dist = vec![f32::MAX; nx * ny];
    for k in 0..nx * ny {
        if lab[k] != u8::MAX {
            dist[k] = 0.0;
        }
    }
    let r2 = std::f32::consts::SQRT_2;
    let terre: Vec<bool> = lab.iter().map(|v| *v != u8::MAX).collect();
    let mut mer = cote;
    let mut relax = |dist: &mut Vec<f32>, lab: &mut Vec<u8>, k: usize, kk: usize, w: f32| {
        if dist[kk] + w < dist[k] {
            dist[k] = dist[kk] + w;
            lab[k] = lab[kk];
            mer[k] = mer[kk];
        }
    };
    for j in 0..ny {
        for i in 0..nx {
            let k = j * nx + i;
            if i > 0 {
                relax(&mut dist, &mut lab, k, k - 1, 1.0);
            }
            if j > 0 {
                relax(&mut dist, &mut lab, k, k - nx, 1.0);
                if i > 0 {
                    relax(&mut dist, &mut lab, k, k - nx - 1, r2);
                }
                if i + 1 < nx {
                    relax(&mut dist, &mut lab, k, k - nx + 1, r2);
                }
            }
        }
    }
    for j in (0..ny).rev() {
        for i in (0..nx).rev() {
            let k = j * nx + i;
            if i + 1 < nx {
                relax(&mut dist, &mut lab, k, k + 1, 1.0);
            }
            if j + 1 < ny {
                relax(&mut dist, &mut lab, k, k + nx, 1.0);
                if i + 1 < nx {
                    relax(&mut dist, &mut lab, k, k + nx + 1, r2);
                }
                if i > 0 {
                    relax(&mut dist, &mut lab, k, k + nx - 1, r2);
                }
            }
        }
    }
    let kd = rang.get(p.dept.as_str()).copied().ctx(format!("département {} absent des données", p.dept))?;
    let mut propres = BTreeMap::new();
    for ty in (y0 / 1000.0) as i32..(y1 / 1000.0) as i32 {
        for tx in (x0 / 1000.0) as i32..(x1 / 1000.0) as i32 {
            let t = TileId { ix: tx, iy: ty };
            let (cx, cy) = t.centre();
            let (i, j) = (((cx - x0) / res) as usize, ((cy - y0) / res) as usize);
            let k = j * nx + i;
            let dk = dist[k] * res as f32 / 1000.0;
            // Une tile sans commune et à l'étranger n'est pas du jeu (gris).
            let avec_terre = (0..100).any(|c| terre[(j - 5 + c / 10) * nx + i - 5 + c % 10]);
            if lab[k] == kd && dk as f64 <= p.mer_km && (avec_terre || mer[k]) {
                propres.insert(t, dk);
            }
        }
    }
    if !p.essai.is_empty() {
        propres.retain(|t, _| p.essai.contains(t));
    }
    let mut tous: BTreeMap<TileId, (bool, f32)> = propres.iter().map(|(t, d)| (*t, (true, *d))).collect();
    for t in propres.keys() {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let v = TileId { ix: t.ix + dx, iy: t.iy + dy };
                tous.entry(v).or_insert((false, f32::NAN));
            }
        }
    }
    let tiles: Vec<TileId> = tous.keys().copied().collect();
    let pos = tiles.iter().enumerate().map(|(k, t)| (*t, k)).collect();
    let propre = tous.values().map(|v| v.0).collect();
    let dist_cote_km = tous.values().map(|v| v.1).collect();
    let etranger = tiles
        .iter()
        .map(|t| {
            let (i0, j0) = (((t.x0() - x0) / res).round() as i64, ((t.y0() - y0) / res).round() as i64);
            std::array::from_fn(|c| {
                let (i, j) = (i0 + (c % 10) as i64, j0 + (c / 10) as i64);
                // Hors de la mer, même si le centre du bloc est en France : les
                // cases hors commune d'un bloc à cheval sur une frontière terrestre
                // sont étrangères, pas de la mer (Territoire de Belfort : 30
                // tiles avaient de la mer le long de la Suisse). Un bloc de terre
                // n'est « mer » qu'à 300 m du trait de côte.
                i >= 0 && j >= 0 && i < nx as i64 && j < ny as i64 && !mer[j as usize * nx + i as usize]
            })
        })
        .collect();
    Ok(Monde { tiles, pos, propre, dist_cote_km, etranger })
}

// ------------------------------------------------------------ 4. Répartition

fn tiles_de(b: [f64; 4], marge: f64) -> impl Iterator<Item = TileId> {
    let (tx0, tx1) = (((b[0] - marge) / 1000.0).floor() as i32, ((b[2] + marge) / 1000.0).floor() as i32);
    let (ty0, ty1) = (((b[1] - marge) / 1000.0).floor() as i32, ((b[3] + marge) / 1000.0).floor() as i32);
    (ty0..=ty1).flat_map(move |iy| (tx0..=tx1).map(move |ix| TileId { ix, iy }))
}

fn bbox_polys(ps: &[Polygone]) -> [f64; 4] {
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

fn bbox_ligne(l: &Ligne) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for v in l {
        b = [b[0].min(v[0]), b[1].min(v[1]), b[2].max(v[0]), b[3].max(v[1])];
    }
    b
}

fn ranger(m: &Monde, n: usize, marge: f64, bbox: impl Fn(usize) -> [f64; 4]) -> Vec<Vec<u32>> {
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

/// Un morceau de route ou de voie ferrée, découpé aux bords des tiles.
pub struct Morceau {
    pub src: u32,
    pub rang: u16,
    /// Abscisse du début du morceau sur la ligne entière (m).
    pub debut: f64,
    pub pts: Vec<[f64; 3]>,
}

/// Découpe une polyligne aux bords des tiles. Les points de coupe sont
/// calculés une seule fois, en coordonnées globales : les deux tiles ont le
/// même point. Chaque sous-segment va à la tile de son milieu.
pub fn couper(l: &Ligne) -> Vec<(TileId, Vec<[f64; 3]>)> {
    let mut out: Vec<(TileId, Vec<[f64; 3]>)> = Vec::new();
    for s in l.windows(2) {
        let (a, b) = (s[0], s[1]);
        let mut ts = vec![0.0, 1.0];
        for ax in 0..2 {
            let (u, v) = (a[ax], b[ax]);
            if u == v {
                continue;
            }
            let (lo, hi) = (u.min(v), u.max(v));
            let mut k = (lo / 1000.0).floor() as i64 + 1;
            while (k as f64) * 1000.0 < hi {
                let t = ((k as f64) * 1000.0 - u) / (v - u);
                if t > 0.0 && t < 1.0 {
                    ts.push(t);
                }
                k += 1;
            }
        }
        ts.sort_by(f64::total_cmp);
        ts.dedup();
        let p = |t: f64| -> [f64; 3] {
            if t == 0.0 {
                a
            } else if t == 1.0 {
                b
            } else {
                [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]), a[2] + t * (b[2] - a[2])]
            }
        };
        for w in ts.windows(2) {
            let (pa, pb) = (p(w[0]), p(w[1]));
            let tm = TileId::de((pa[0] + pb[0]) / 2.0, (pa[1] + pb[1]) / 2.0);
            match out.last_mut() {
                Some((t, pts)) if *t == tm && pts.last() == Some(&pa) => pts.push(pb),
                _ => out.push((tm, vec![pa, pb])),
            }
        }
    }
    out
}

/// Pont (B-03) : un ouvrage « Pont » de la BD TOPO et ce qu'on en déduit.
pub struct Pont {
    pub id: u64,
    pub geom: Geom,
    pub tile: TileId,
    pub longueur: f64,
    pub largeur_dm: u16,
    pub importance: u8,
    pub nature_route: u8,
    pub poids_dt: u16,
    pub franchit: u8, // 1 eau, 2 route, 4 voie ferrée
    pub routes: u16,
    pub portees: Vec<u64>, // identifiants des tronçons portés
    pub voies: u16,
    pub toponyme: String,
    /// Tronçons de route portés, leur axe entier (C-09).
    pub tabliers: Vec<Tablier>,
    /// Coupes au-dessus de l'eau : l'eau d'affichage sous le pont (C-09, B-05).
    pub coupes: Vec<Coupe>,
}

fn echantillons(g: &Geom) -> Vec<[f64; 2]> {
    let mut v = Vec::new();
    let mut ligne = |l: &Ligne| {
        for s in l.windows(2) {
            let d = ((s[1][0] - s[0][0]).powi(2) + (s[1][1] - s[0][1]).powi(2)).sqrt();
            let n = (d / 2.0).ceil().max(1.0) as usize;
            for k in 0..=n {
                let t = k as f64 / n as f64;
                v.push([s[0][0] + t * (s[1][0] - s[0][0]), s[0][1] + t * (s[1][1] - s[0][1])]);
            }
        }
    };
    match g {
        Geom::Lignes(ls) => ls.iter().for_each(&mut ligne),
        Geom::Polygones(ps) => ps.iter().flat_map(|p| p.iter()).for_each(&mut ligne),
        Geom::Point(p) => v.push([p[0], p[1]]),
        Geom::Vide => {}
    }
    v
}

fn dist_seg(p: [f64; 2], l: &Ligne) -> f64 {
    let mut d = f64::MAX;
    for s in l.windows(2) {
        let (ax, ay, bx, by) = (s[0][0], s[0][1], s[1][0], s[1][1]);
        let (vx, vy) = (bx - ax, by - ay);
        let l2 = vx * vx + vy * vy;
        let t = if l2 > 0.0 { (((p[0] - ax) * vx + (p[1] - ay) * vy) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let (dx, dy) = (p[0] - ax - t * vx, p[1] - ay - t * vy);
        d = d.min((dx * dx + dy * dy).sqrt());
    }
    d
}

pub struct Repartition {
    pub bat_r: Vec<Vec<u32>>, // bâtiments à rastériser (boîte)
    pub bat_p: Vec<Vec<u32>>, // bâtiments possédés (centroïde)
    pub bat_hors: usize,
    pub routes: Vec<Vec<Morceau>>,
    pub voies: Vec<Vec<Morceau>>,
    pub routes_r: Vec<Vec<u32>>, // routes à rastériser (critère de la zone)
    pub murs: Vec<Vec<u32>>,
    pub veg: Vec<Vec<u32>>,
    pub haies: Vec<Vec<u32>>,
    pub eaux_s: Vec<Vec<u32>>,
    pub eaux_l: Vec<Vec<u32>>,
    pub estran: Vec<Vec<u32>>,
    pub communes: Vec<Vec<u32>>,
    pub lieux: Vec<Vec<u32>>,
    /// Ponts, triés par identifiant, et ceux de chaque tile (indices).
    pub ponts: Vec<Pont>,
    pub ponts_t: Vec<Vec<u32>>,
    /// Marques des routes (indice des routes) et carrefours (C-09).
    pub marquage: Marquage,
    /// Carrefours de chaque tile (indices).
    pub carrefours_t: Vec<Vec<u32>>,
    pub points_pop: Vec<Vec<(f64, f64, u32)>>,
    pub longueur_routes_src: f64,
    pub longueur_routes_morceaux: f64,
    pub ponts_stats: BTreeMap<String, u64>,
}

pub fn repartir(d: &Donnees, m: &Monde, pop_points: &[(f64, f64, u32)]) -> Repartition {
    let bat_r = ranger(m, d.batiments.len(), 0.0, |k| bbox_polys(&d.batiments[k].polys));
    let (bat_p, bat_hors) = posseder_batiments(d, m);
    // Routes et voies ferrées découpées aux bords.
    let (routes, ls, lm) = decouper(m, d.routes.iter().map(|r| &r.ligne).collect());
    let (voies, _, _) = decouper(m, d.voies.iter().map(|r| &r.ligne).collect());
    let routes_r = ranger(m, d.routes.len(), 2.0, |k| {
        let r = &d.routes[k];
        if r.pos_sol < 0 || r.nature == 9 || r.nature == 11 { [1.0, 1.0, 0.0, 0.0] } else { bbox_ligne(&r.ligne) }
    });
    let murs = ranger(m, d.constructions.len(), 2.0, |k| {
        let c = &d.constructions[k];
        if matches!(c.nature.as_str(), "Mur" | "Mur anti-bruit") { c.geom.bbox() } else { [1.0, 1.0, 0.0, 0.0] }
    });
    let veg = ranger(m, d.vegetation.len(), 0.0, |k| bbox_polys(&d.vegetation[k].polys));
    let haies = ranger(m, d.haies.len(), 5.0, |k| bbox_ligne(&d.haies[k].ligne));
    let eaux_s = ranger(m, d.eaux_surf.len(), 0.0, |k| bbox_polys(&d.eaux_surf[k].polys));
    let eaux_l = ranger(m, d.eaux_lin.len(), 8.0, |k| bbox_ligne(&d.eaux_lin[k].ligne));
    let estran = ranger(m, d.estran.len(), 0.0, |k| bbox_polys(&d.estran[k].polys));
    let communes = ranger(m, d.communes.len(), 0.0, |k| bbox_polys(&d.communes[k].polys));
    let lieux_r = ranger(m, d.lieux.len(), 0.0, |k| {
        let b = d.lieux[k].geom.bbox();
        let (x, y) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
        [x, y, x, y]
    });
    let mut points_pop = vec![Vec::new(); m.n()];
    for &(x, y, n) in pop_points {
        if let Some(&t) = m.pos.get(&TileId::de(x, y)) {
            points_pop[t].push((x, y, n));
        }
    }
    let ponts_v = ponts(d, m, &eaux_l, &eaux_s, &communes);
    let (ponts, ponts_t, mut st) = ranger_ponts(m, ponts_v);
    compter_troncons(d, m, &routes, &mut st);
    let marquage = marquage::marquer(&d.routes);
    let carrefours_t = ranger(m, marquage.carrefours.len(), 0.0, |k| {
        let c = &marquage.carrefours[k].contour;
        c.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| {
            [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
        })
    });
    let b = &marquage.bilan;
    for (cle, n) in [
        ("carrefours", b.carrefours),
        ("carrefours_regroupes", b.regroupes),
        ("marques_feux", b.feux),
        ("marques_stop", b.stops),
        ("marques_cedez", b.cedez),
        ("passages_pietons", b.passages),
        ("routes_avec_zones", b.routes_avec_zones),
    ] {
        st.insert(cle.into(), n as u64);
    }
    Repartition {
        bat_r,
        bat_p,
        bat_hors,
        routes,
        voies,
        routes_r,
        murs,
        veg,
        haies,
        eaux_s,
        eaux_l,
        estran,
        communes,
        lieux: lieux_r,
        ponts,
        ponts_t,
        marquage,
        carrefours_t,
        points_pop,
        longueur_routes_src: ls,
        longueur_routes_morceaux: lm,
        ponts_stats: st,
    }
}

/// Bâtiments possédés par chaque tile (celle de leur centroïde), et le nombre de ceux qui
/// tombent hors des tiles traitées.
fn posseder_batiments(d: &Donnees, m: &Monde) -> (Vec<Vec<u32>>, usize) {
    let mut bat_p = vec![Vec::new(); m.n()];
    let mut bat_hors = 0;
    for (k, b) in d.batiments.iter().enumerate() {
        match m.pos.get(&TileId::de(b.cx, b.cy)) {
            Some(&t) => bat_p[t].push(k as u32),
            None => bat_hors += 1,
        }
    }
    (bat_p, bat_hors)
}

/// Lignes découpées aux bords des tiles, rangées par tile ; longueurs totales des sources
/// et des morceaux (contrôle de la découpe).
fn decouper(m: &Monde, lignes: Vec<&Ligne>) -> (Vec<Vec<Morceau>>, f64, f64) {
    let morceaux: Vec<Vec<(TileId, Vec<[f64; 3]>)>> = lignes.par_iter().map(|l| couper(l)).collect();
    let mut par_tile: Vec<Vec<Morceau>> = (0..m.n()).map(|_| Vec::new()).collect();
    let (mut ls, mut lm) = (0.0, 0.0);
    for (src, ms) in morceaux.into_iter().enumerate() {
        ls += longueur(lignes[src]);
        let mut debut = 0.0;
        for (rang, (t, pts)) in ms.into_iter().enumerate() {
            let l = longueur(&pts);
            lm += l;
            if let Some(&i) = m.pos.get(&t) {
                par_tile[i].push(Morceau { src: src as u32, rang: rang as u16, debut, pts });
            }
            debut += l;
        }
    }
    (par_tile, ls, lm)
}

/// Objets rangés par tile parmi lesquels on cherche ce qu'un pont porte et franchit.
struct Voisinage<'a> {
    routes: &'a [Vec<u32>],
    voies: &'a [Vec<u32>],
    eaux_l: &'a [Vec<u32>],
    eaux_s: &'a [Vec<u32>],
    communes: &'a [Vec<u32>],
    boites_communes: &'a [[f64; 4]],
}

/// Une tile est assez près de la côte pour qu'un pont y franchisse la mer (km).
const PONT_SUR_LA_MER_KM: f32 = 2.0;

/// Eau au point `p` (bits de l'occupation) : surfaces d'eau, cours d'eau, et la mer hors de
/// toute commune (sauf à l'étranger).
fn eau_en(d: &Donnees, m: &Monde, v: &Voisinage, p: [f64; 2]) -> u8 {
    let t = TileId::de(p[0], p[1]);
    let Some(&i) = m.pos.get(&t) else { return 0 };
    let mut bits = 0;
    for &k in &v.eaux_s[i] {
        let e = &d.eaux_surf[k as usize];
        if dans_poly(p, &e.polys) {
            bits |= if e.classe == 2 { OCC_SALEE } else { OCC_EAU };
        }
    }
    if bits == 0
        && v.eaux_l[i]
            .iter()
            .any(|&k| dist_seg(p, &d.eaux_lin[k as usize].ligne) <= d.eaux_lin[k as usize].demi.max(1.0))
    {
        bits |= OCC_EAU;
    }
    if m.dist_cote_km[i] < PONT_SUR_LA_MER_KM {
        let dans = |k: &u32| {
            let b = v.boites_communes[*k as usize];
            p[0] >= b[0] && p[0] <= b[2] && p[1] >= b[1] && p[1] <= b[3] && dans_poly(p, &d.communes[*k as usize].polys)
        };
        let (a, b) = (((p[0] - t.x0()) / 100.0) as usize, ((p[1] - t.y0()) / 100.0) as usize);
        if !v.communes[i].iter().any(dans) && !m.etranger[i][b.min(9) * 10 + a.min(9)] {
            bits |= OCC_MER;
        }
    }
    bits
}

/// Ponts : un ouvrage « Pont » ; routes dessus (position ≥ 1, à moins de
/// 5 m), ce qu'il franchit (eau, route ou voie au sol, à moins de 3 m).
fn ponts(d: &Donnees, m: &Monde, eaux_l: &[Vec<u32>], eaux_s: &[Vec<u32>], communes: &[Vec<u32>]) -> Vec<Option<Pont>> {
    let routes_g = ranger(m, d.routes.len(), 0.0, |k| bbox_ligne(&d.routes[k].ligne));
    let voies_g = ranger(m, d.voies.len(), 0.0, |k| bbox_ligne(&d.voies[k].ligne));
    let boites_communes: Vec<[f64; 4]> = d.communes.iter().map(|c| bbox_polys(&c.polys)).collect();
    let v =
        Voisinage { routes: &routes_g, voies: &voies_g, eaux_l, eaux_s, communes, boites_communes: &boites_communes };
    let ouvrages: Vec<usize> = (0..d.constructions.len()).filter(|&k| d.constructions[k].nature == "Pont").collect();
    ouvrages.par_iter().map(|&k| pont(d, m, &v, k)).collect()
}

/// Un ouvrage « Pont » (indice dans les constructions) et ce qu'on en déduit ; aucun si sa
/// tile n'est pas traitée.
fn pont(d: &Donnees, m: &Monde, v: &Voisinage, k: usize) -> Option<Pont> {
    let c = &d.constructions[k];
    let b = c.geom.bbox();
    let tile = TileId::de((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let &ti = m.pos.get(&tile)?;
    let ech = echantillons(&c.geom);
    let mut tabliers_v = Vec::new();
    let mut cand_r = BTreeSet::new();
    let mut cand_v = BTreeSet::new();
    let mut cand_el = BTreeSet::new();
    let mut cand_es = BTreeSet::new();
    for t in tiles_de(b, 5.0) {
        if let Some(&i) = m.pos.get(&t) {
            cand_r.extend(v.routes[i].iter().copied());
            cand_v.extend(v.voies[i].iter().copied());
            cand_el.extend(v.eaux_l[i].iter().copied());
            cand_es.extend(v.eaux_s[i].iter().copied());
        }
    }
    let mut portees = BTreeSet::new();
    let pres = |l: &Ligne, s: f64| ech.iter().any(|p| dist_seg(*p, l) <= s);
    let (mut largeur_dm, mut importance, mut nature_route, mut poids_dt, mut nr, mut nv, mut franchit) =
        (0u16, 9u8, 255u8, 0u16, 0u16, 0u16, 0u8);
    for &r in &cand_r {
        let r = &d.routes[r as usize];
        if r.pos_sol >= 1 && pres(&r.ligne, 5.0) {
            nr += 1;
            portees.insert(r.id);
            tabliers_v.push(Tablier {
                route: r.id,
                nature: r.nature,
                largeur_dm: r.largeur_dm,
                ligne: r.ligne.clone(),
            });
            largeur_dm = largeur_dm.max(r.largeur_dm);
            if r.importance < importance {
                importance = r.importance;
                nature_route = r.nature;
            }
            if r.poids_dt > 0 {
                poids_dt = if poids_dt == 0 { r.poids_dt } else { poids_dt.min(r.poids_dt) };
            }
        } else if r.pos_sol == 0 && pres(&r.ligne, 3.0) {
            franchit |= 2;
        }
    }
    for &vo in &cand_v {
        let vo = &d.voies[vo as usize];
        if vo.pos_sol >= 1 && pres(&vo.ligne, 5.0) {
            nv += 1;
        } else if vo.pos_sol == 0 && pres(&vo.ligne, 3.0) {
            franchit |= 4;
        }
    }
    for &e in &cand_el {
        if pres(&d.eaux_lin[e as usize].ligne, 3.0) {
            franchit |= 1;
        }
    }
    if franchit & 1 == 0 {
        for &e in &cand_es {
            if ech.iter().any(|p| dans_poly(*p, &d.eaux_surf[e as usize].polys)) {
                franchit |= 1;
                break;
            }
        }
    }
    let longueur = match &c.geom {
        Geom::Lignes(ls) => ls.iter().map(|l| longueur(l)).sum(),
        _ => (b[2] - b[0]).max(b[3] - b[1]),
    };
    let coupes = if franchit & 1 != 0 || m.dist_cote_km[ti] < PONT_SUR_LA_MER_KM {
        tabliers::coupes(&c.geom, &tabliers_v, |p| eau_en(d, m, v, p))
    } else {
        Vec::new()
    };
    Some(Pont {
        id: c.id,
        geom: c.geom.clone(),
        tile,
        longueur,
        largeur_dm,
        importance,
        nature_route,
        poids_dt,
        franchit,
        routes: nr,
        portees: portees.into_iter().collect(),
        voies: nv,
        toponyme: c.toponyme.clone(),
        tabliers: tabliers_v,
        coupes,
    })
}

/// Ponts, triés par identifiant, et ceux de chaque tile qu'ils touchent (emprise, tabliers et
/// eau dessous : un pont y est rangé entier, C-09) ; leurs statistiques (tiles du département
/// seulement, chaque pont une fois, dans sa tile).
fn ranger_ponts(m: &Monde, ponts_v: Vec<Option<Pont>>) -> (Vec<Pont>, Vec<Vec<u32>>, BTreeMap<String, u64>) {
    let mut liste: Vec<Pont> = ponts_v.into_iter().flatten().collect();
    liste.sort_by_key(|p| p.id);
    let par_tile = ranger(m, liste.len(), 2.0, |k| tabliers::boite(&liste[k].geom, &liste[k].tabliers));
    let mut st: BTreeMap<String, u64> = BTreeMap::new();
    for p in &liste {
        let i = m.pos[&p.tile];
        if m.propre[i] {
            *st.entry("ponts".into()).or_default() += 1;
            *st.entry(format!(
                "franchit_{}",
                ["rien", "eau", "route", "eau+route", "voie", "eau+voie", "route+voie", "tout"][p.franchit as usize]
            ))
            .or_default() += 1;
            *st.entry(format!("routes_dessus_{}", p.routes.min(3))).or_default() += 1;
            if p.voies > 0 {
                *st.entry("porte_voie_ferree".into()).or_default() += 1;
            }
            if p.poids_dt > 0 {
                *st.entry("restriction_poids".into()).or_default() += 1;
            }
            if p.largeur_dm > 0 {
                *st.entry("largeur_connue".into()).or_default() += 1;
            }
            *st.entry(format!("importance_{}", p.importance)).or_default() += 1;
            if !p.coupes.is_empty() {
                *st.entry("eau_sous_le_tablier".into()).or_default() += 1;
            }
        }
    }
    (liste, par_tile, st)
}

/// Statistiques des tronçons (tiles du département), dont ceux sur ouvrage sans pont associé.
fn compter_troncons(d: &Donnees, m: &Monde, routes: &[Vec<Morceau>], st: &mut BTreeMap<String, u64>) {
    for (i, rs) in routes.iter().enumerate() {
        if !m.propre[i] {
            continue;
        }
        for mo in rs {
            let r = &d.routes[mo.src as usize];
            if r.pos_sol >= 1 && mo.rang == 0 {
                *st.entry("troncons_sur_ouvrage".into()).or_default() += 1;
                if r.poids_dt > 0 {
                    *st.entry("troncons_sur_ouvrage_avec_poids".into()).or_default() += 1;
                }
            }
            if mo.rang == 0 {
                *st.entry("troncons".into()).or_default() += 1;
                if r.poids_dt > 0 {
                    *st.entry("troncons_avec_poids".into()).or_default() += 1;
                }
            }
        }
    }
}

/// Mairie de chaque commune : la zone « Mairie » principale (sans détail ou
/// « Hôtel de ville »), la plus grande si plusieurs ; son bâtiment est le plus
/// grand bâtiment dont le centroïde est dans la zone, sinon le plus proche à
/// moins de 100 m. Renvoie commune → (id du lieu, indice du bâtiment).
pub fn mairies(d: &Donnees, m: &Monde, r: &Repartition) -> BTreeMap<String, (u64, Option<usize>)> {
    let mut par_commune: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (k, l) in d.lieux.iter().enumerate() {
        if l.type_ == 0 && !l.insee.is_empty() {
            par_commune.entry(l.insee.clone()).or_default().push(k);
        }
    }
    let mut out = BTreeMap::new();
    for (code, ks) in par_commune {
        let Some(k) = ks.iter().copied().max_by(|&a, &b| {
            let sa = match &d.lieux[a].geom {
                Geom::Polygones(p) => objets::surface_centroide(p).0,
                _ => 0.0,
            };
            let sb = match &d.lieux[b].geom {
                Geom::Polygones(p) => objets::surface_centroide(p).0,
                _ => 0.0,
            };
            sa.total_cmp(&sb).then(d.lieux[b].id.cmp(&d.lieux[a].id))
        }) else {
            continue;
        };
        let l = &d.lieux[k];
        let b = l.geom.bbox();
        let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
        let mut meilleur: Option<(f64, u64, usize)> = None;
        let mut proche: Option<(f64, u64, usize)> = None;
        for t in tiles_de(b, 100.0) {
            if let Some(&i) = m.pos.get(&t) {
                for &bk in &r.bat_p[i] {
                    let bt = &d.batiments[bk as usize];
                    if let Geom::Polygones(ps) = &l.geom
                        && dans_poly([bt.cx, bt.cy], ps)
                    {
                        let c = (bt.emprise, u64::MAX - bt.id, bk as usize);
                        if meilleur.is_none_or(|m| (c.0, c.1) > (m.0, m.1)) {
                            meilleur = Some(c);
                        }
                    }
                    let dd = ((bt.cx - cx).powi(2) + (bt.cy - cy).powi(2)).sqrt();
                    if dd <= 100.0 {
                        let c = (dd, bt.id, bk as usize);
                        if proche.is_none_or(|m| (c.0, c.1) < (m.0, m.1)) {
                            proche = Some(c);
                        }
                    }
                }
            }
        }
        out.insert(code, (l.id, meilleur.or(proche).map(|m| m.2)));
    }
    out
}

// ------------------------------------------------------------ 6. Passe 1

pub use beta1_common::tile::codes::{
    OCC_FOREIGN as OCC_ETRANGER, OCC_FORESHORE as OCC_ESTRAN, OCC_SALT as OCC_SALEE, OCC_SEA as OCC_MER,
    OCC_WATER as OCC_EAU,
};

pub const ETAPES_TILE: &[&str] =
    &["bati", "franch", "communes", "occupation", "composantes", "encodage", "zone", "relief", "assemblage"];

pub struct P1 {
    pub franch: Bitmap,
    pub mer: Bitmap,
    pub resume: zone::Resume,
    pub sections: Vec<Section>,
    pub nb_bat: u32,
    pub part_bati: f64,
    pub cases_mer: usize,
    pub cases_hors: usize,
    pub rues: Bitmap,
    pub habitants: u32,
    pub hab_points: u32,
    pub fragments: Vec<(u32, u32, u32)>,
    pub plus_grand: Vec<(u32, f64, u64, usize)>,
    pub adj: BTreeSet<(u32, u32)>,
    pub comm_bords: [Vec<u32>; 4],
    pub murs_cases: usize,
    pub ms: [f64; 9],
}

fn enc_poly(e: &mut Ecrivain, p: &Polygone, cx: f64, cy: f64) {
    e.varint(p.len() as u64);
    for a in p {
        // Anneau fermé en GeoPackage : le dernier point répète le premier.
        let n = if a.len() > 1 && a[0] == a[a.len() - 1] { a.len() - 1 } else { a.len() };
        e.varint(n as u64);
        let (mut px, mut py) = (0i64, 0i64);
        for v in &a[..n] {
            let (x, y) = (q(v[0], cx), q(v[1], cy));
            e.svarint(x - px);
            e.svarint(y - py);
            (px, py) = (x, y);
        }
    }
}

fn enc_ligne(e: &mut Ecrivain, l: &[[f64; 3]], cx: f64, cy: f64, z: bool) {
    e.varint(l.len() as u64);
    let (mut px, mut py, mut pz) = (0i64, 0i64, 0i64);
    for v in l {
        let (x, y) = (q(v[0], cx), q(v[1], cy));
        e.svarint(x - px);
        e.svarint(y - py);
        (px, py) = (x, y);
        if z {
            let zz = (v[2] * 10.0).round() as i64;
            e.svarint(zz - pz);
            pz = zz;
        }
    }
}

pub fn enc_geom(e: &mut Ecrivain, g: &Geom, cx: f64, cy: f64) {
    match g {
        Geom::Vide => e.u8(0),
        Geom::Point(p) => {
            e.u8(1);
            e.svarint(q(p[0], cx));
            e.svarint(q(p[1], cy));
        }
        Geom::Lignes(ls) => {
            e.u8(2);
            e.varint(ls.len() as u64);
            for l in ls {
                enc_ligne(e, l, cx, cy, false);
            }
        }
        Geom::Polygones(ps) => {
            e.u8(3);
            e.varint(ps.len() as u64);
            for p in ps {
                enc_poly(e, p, cx, cy);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn passe1(
    t: TileId,
    i: usize,
    d: &Donnees,
    r: &Repartition,
    p: &Params,
    hab_bat: &HashMap<usize, u32>,
    codes: &[u32],
    etranger: &[bool; 100],
) -> Res<P1> {
    let mut chrono = [0f64; 9];
    let (x0, y0) = (t.x0(), t.y0());
    let (cx, cy) = t.centre();
    let w1 = Fenetre::tile(x0, y0, 1.0);
    let ct = Cadre { i, d, r, x0, y0, cx, cy, w2: Fenetre::tile(x0, y0, 2.0) };

    // Bâti à 1 m.
    let t0 = Instant::now();
    let bati1 = bati_1m(&ct, w1);
    let part_bati = bati1.compte() as f64 / 1e6;
    chrono[0] = ms(t0);

    // Franchissable à 2 m : majorité, moins les murs.
    let t0 = Instant::now();
    let (mut franch, murs_cases) = franchissable(&ct, bati1, p.murs);
    chrono[1] = ms(t0);

    // Communes à 2 m : indice dans la liste des communes, u16::MAX = mer.
    let t0 = Instant::now();
    let comm = communes_2m(&ct);
    let (mer, cases_mer, cases_hors) = mer_et_etranger(&comm, etranger, &mut franch);
    let fr = fragments(&ct, &comm, hab_bat);
    let adj = adjacence(&comm, codes);
    let cc = |k: u16| if k == u16::MAX { u32::MAX } else { codes[k as usize] };
    let comm_bords = [
        (0..500).map(|b| cc(comm[b * 500])).collect(),
        (0..500).map(|b| cc(comm[b * 500 + 499])).collect(),
        (0..500).map(|a| cc(comm[a])).collect(),
        (0..500).map(|a| cc(comm[499 * 500 + a])).collect(),
    ];
    chrono[2] = ms(t0);

    // Occupation du sol à 2 m.
    let t0 = Instant::now();
    let (occ, sous_ponts) = occupation(&ct, &comm, etranger);
    chrono[3] = ms(t0);

    // Composantes de la zone (passe 1).
    let t0 = Instant::now();
    let (resume, rues) = composantes(&ct, &franch, &mer);
    chrono[4] = ms(t0);

    // Encodage des couches.
    let t0 = Instant::now();
    let mut sections = Vec::new();
    sections.extend(enc_reseau(&ct, p.niveau)?);
    if !r.ponts_t[i].is_empty() {
        sections.push(enc_ponts(&ct, &sous_ponts, p.niveau)?);
    }
    sections.extend(enc_carrefours(&ct, p.niveau)?);
    sections.push(tuile::compresser(Sec::Occupation, &occ, p.niveau)?);
    sections.push(enc_communes(&comm, &fr, &mer, cases_hors, codes, p.niveau)?);
    sections.extend(enc_lieux(&ct, p.niveau)?);
    chrono[5] = ms(t0);
    Ok(P1 {
        franch,
        mer,
        resume,
        sections,
        nb_bat: r.bat_p[i].len() as u32,
        part_bati,
        cases_mer,
        cases_hors,
        rues,
        habitants: fr.habitants,
        hab_points: fr.hab_points,
        fragments: fr.liste.iter().enumerate().map(|(k, c)| (codes[*c as usize], fr.frag[c], fr.hab[k])).collect(),
        plus_grand: fr.plus_grand.into_iter().map(|(c, v)| (codes[c as usize], v.0, v.1, v.2)).collect(),
        adj,
        comm_bords,
        murs_cases,
        ms: chrono,
    })
}

/// Ce que les étapes de la passe 1 lisent d'une tile : son indice, les données, la
/// répartition, son coin, son centre et sa fenêtre à 2 m.
struct Cadre<'a> {
    i: usize,
    d: &'a Donnees,
    r: &'a Repartition,
    x0: f64,
    y0: f64,
    cx: f64,
    cy: f64,
    w2: Fenetre,
}

/// La case de 100 m de la case de 2 m `k` est-elle hors commune et à l'étranger ?
fn dehors(etranger: &[bool; 100], k: usize) -> bool {
    etranger[k / 500 / 50 * 10 + k % 500 / 50]
}

/// Bâti à 1 m : les bâtiments à rastériser de la tile.
fn bati_1m(ct: &Cadre, w1: Fenetre) -> Bitmap {
    let mut bati1 = Bitmap::new(1000);
    for &k in &ct.r.bat_r[ct.i] {
        for poly in &ct.d.batiments[k as usize].polys {
            raster::polygone(w1, poly, |a, b| bati1.set(a, b));
        }
    }
    bati1
}

/// Franchissable à 2 m : majorité du non-bâti à 1 m, moins les murs (si demandé) ; et le
/// nombre de cases ôtées par les murs.
fn franchissable(ct: &Cadre, bati1: Bitmap, murs: bool) -> (Bitmap, usize) {
    let mut franch = raster::majorite_2m(&bati1);
    let mut murs_cases = 0;
    if murs {
        for &k in &ct.r.murs[ct.i] {
            if let Geom::Lignes(ls) = &ct.d.constructions[k as usize].geom {
                for l in ls {
                    raster::ligne(ct.w2, l, 1.5, |a, b| {
                        if franch.get(a, b) {
                            franch.clear(a, b);
                            murs_cases += 1;
                        }
                    });
                }
            }
        }
    }
    drop(bati1);
    (franch, murs_cases)
}

/// Communes à 2 m : indice dans la liste des communes, u16::MAX = mer.
fn communes_2m(ct: &Cadre) -> Vec<u16> {
    let mut comm = vec![u16::MAX; 250_000];
    for &k in &ct.r.communes[ct.i] {
        for poly in &ct.d.communes[k as usize].polys {
            raster::polygone(ct.w2, poly, |a, b| comm[b * 500 + a] = k as u16);
        }
    }
    comm
}

/// Cases hors commune : la mer (masque), le nombre de cases en mer et hors commune ; celles
/// à l'étranger ne sont pas franchissables.
fn mer_et_etranger(comm: &[u16], etranger: &[bool; 100], franch: &mut Bitmap) -> (Bitmap, usize, usize) {
    let mut mer = Bitmap::new(500);
    let (mut cases_mer, mut cases_hors) = (0, 0);
    for (k, &c) in comm.iter().enumerate().take(250_000) {
        if c == u16::MAX {
            mer.set(k % 500, k / 500);
            cases_hors += 1;
            if dehors(etranger, k) {
                franch.clear(k % 500, k / 500);
            } else {
                cases_mer += 1;
            }
        }
    }
    (mer, cases_mer, cases_hors)
}

/// Fragments de communes d'une tile et leurs habitants.
struct Fragments {
    /// Communes présentes (indice dans la liste des communes) → nombre de cases.
    frag: BTreeMap<u16, u32>,
    /// Les mêmes communes, dans l'ordre : la position est l'indice local du fragment.
    liste: Vec<u16>,
    /// Habitants par fragment.
    hab: Vec<u32>,
    habitants: u32,
    hab_points: u32,
    /// Par commune : le plus grand bâtiment possédé (emprise, identifiant, indice).
    plus_grand: BTreeMap<u16, (f64, u64, usize)>,
}

/// Fragments : communes présentes, par nombre de cases ; habitants des bâtiments possédés et
/// des points de population, chacun au fragment de sa case.
fn fragments(ct: &Cadre, comm: &[u16], hab_bat: &HashMap<usize, u32>) -> Fragments {
    let (x0, y0) = (ct.x0, ct.y0);
    let mut frag: BTreeMap<u16, u32> = BTreeMap::new();
    for &c in comm {
        if c != u16::MAX {
            *frag.entry(c).or_default() += 1;
        }
    }
    let frag_l: Vec<u16> = frag.keys().copied().collect();
    let mut hab_frag = vec![0u32; frag_l.len()];
    let fragment_de = |x: f64, y: f64| -> Option<usize> {
        let (a, b) = (((x - x0) / 2.0).floor() as i64, ((y - y0) / 2.0).floor() as i64);
        let c =
            if (0..500).contains(&a) && (0..500).contains(&b) { comm[b as usize * 500 + a as usize] } else { u16::MAX };
        if c != u16::MAX {
            frag_l.iter().position(|&f| f == c)
        } else if let Some((mx, _)) = frag.iter().max_by_key(|(c, n)| (**n, std::cmp::Reverse(**c))) {
            // Centroïde en mer (digue, quai) : le plus grand fragment.
            frag_l.iter().position(|f| f == mx)
        } else {
            None
        }
    };
    let mut habitants = 0u32;
    let mut plus_grand: BTreeMap<u16, (f64, u64, usize)> = BTreeMap::new();
    for &k in &ct.r.bat_p[ct.i] {
        let b = &ct.d.batiments[k as usize];
        let f = fragment_de(b.cx, b.cy);
        if let Some(f) = f {
            if let Some(&h) = hab_bat.get(&(k as usize)) {
                hab_frag[f] += h;
                habitants += h;
            }
            let c = frag_l[f];
            let e = plus_grand.entry(c).or_insert((0.0, 0, 0));
            if (b.emprise, u64::MAX - b.id) > (e.0, u64::MAX - e.1) {
                *e = (b.emprise, b.id, k as usize);
            }
        }
    }
    let mut hab_points = 0u32;
    for &(x, y, n) in &ct.r.points_pop[ct.i] {
        if let Some(f) = fragment_de(x, y) {
            hab_frag[f] += n;
            habitants += n;
            hab_points += n;
        }
    }
    Fragments { frag, liste: frag_l, hab: hab_frag, habitants, hab_points, plus_grand }
}

/// Adjacence des communes (cases voisines de communes différentes), en codes INSEE.
fn adjacence(comm: &[u16], codes: &[u32]) -> BTreeSet<(u32, u32)> {
    let mut adj = BTreeSet::new();
    for b in 0..500 {
        for a in 0..500 {
            let c = comm[b * 500 + a];
            if c == u16::MAX {
                continue;
            }
            for (da, db) in [(1usize, 0usize), (0, 1)] {
                let (aa, bb) = (a + da, b + db);
                if aa < 500 && bb < 500 {
                    let c2 = comm[bb * 500 + aa];
                    if c2 != u16::MAX && c2 != c {
                        let (u, v) = (codes[c as usize], codes[c2 as usize]);
                        adj.insert((u.min(v), u.max(v)));
                    }
                }
            }
        }
    }
    adj
}

/// Occupation du sol à 2 m : végétation, haies, eaux, estran ; hors commune, mer ou étranger.
/// Occupation du sol à 2 m, et les cases de chaque pont de la tile (`ponts_t`) où l'eau a été
/// mise sous son tablier.
fn occupation(ct: &Cadre, comm: &[u16], etranger: &[bool; 100]) -> (Vec<u8>, Vec<Vec<u32>>) {
    let (d, i, w2) = (ct.d, ct.i, ct.w2);
    let mut occ = vec![0u8; 250_000];
    for &k in &ct.r.veg[i] {
        let v = &d.vegetation[k as usize];
        for poly in &v.polys {
            raster::polygone(w2, poly, |a, b| occ[b * 500 + a] = (occ[b * 500 + a] & 0xF0) | v.classe);
        }
    }
    for &k in &ct.r.haies[i] {
        let h = &d.haies[k as usize];
        raster::ligne(w2, &h.ligne, h.demi.max(1.0), |a, b| {
            if occ[b * 500 + a] & 0x0F == 0 {
                occ[b * 500 + a] |= 5;
            }
        });
    }
    for &k in &ct.r.eaux_s[i] {
        let e = &d.eaux_surf[k as usize];
        let bit = if e.classe == 2 { OCC_SALEE } else { OCC_EAU };
        for poly in &e.polys {
            raster::polygone(w2, poly, |a, b| occ[b * 500 + a] |= bit);
        }
    }
    for &k in &ct.r.eaux_l[i] {
        let e = &d.eaux_lin[k as usize];
        raster::ligne(w2, &e.ligne, e.demi.max(1.0), |a, b| occ[b * 500 + a] |= OCC_EAU);
    }
    for &k in &ct.r.estran[i] {
        for poly in &d.estran[k as usize].polys {
            raster::polygone(w2, poly, |a, b| occ[b * 500 + a] |= OCC_ESTRAN);
        }
    }
    for k in 0..250_000 {
        if comm[k] == u16::MAX {
            occ[k] = if dehors(etranger, k) { OCC_ETRANGER } else { occ[k] | OCC_MER };
        }
    }
    // Eau sous les tabliers (C-09) : pour l'affichage ; sous un pont debout, le passage reste
    // celui de la terre (P_TABLIER, B-05).
    let sous_ponts = ct.r.ponts_t[i]
        .iter()
        .map(|&k| {
            let mut cases = Vec::new();
            tabliers::rasteriser(&ct.r.ponts[k as usize].coupes, w2, |a, b, bits| {
                let c = b * 500 + a;
                if occ[c] != OCC_ETRANGER {
                    occ[c] |= bits;
                    cases.push(c as u32);
                }
            });
            cases.sort_unstable();
            cases.dedup();
            cases
        })
        .collect();
    (occ, sous_ponts)
}

/// Composantes de la zone (passe 1) : franchissable hors mer, résumé par rapport aux routes ;
/// et les rues (routes au sol de nature ≤ 6), pour les portes.
fn composantes(ct: &Cadre, franch: &Bitmap, mer: &Bitmap) -> (zone::Resume, Bitmap) {
    let (d, w2) = (ct.d, ct.w2);
    let mut cand = franch.clone();
    for (m1, m2) in cand.mots.iter_mut().zip(&mer.mots) {
        *m1 &= !m2;
    }
    let mut routes2 = Bitmap::new(500);
    for &k in &ct.r.routes_r[ct.i] {
        raster::ligne(w2, &d.routes[k as usize].ligne, 1.5, |a, b| routes2.set(a, b));
    }
    let mut rues = Bitmap::new(500);
    for &k in &ct.r.routes_r[ct.i] {
        let ro = &d.routes[k as usize];
        if ro.nature <= 6 && ro.pos_sol == 0 {
            raster::ligne(w2, &ro.ligne, 1.5, |a, b| rues.set(a, b));
        }
    }
    let et = zone::etiqueter(&cand);
    let resume = zone::resumer(&et, &routes2);
    drop(et);
    (resume, rues)
}

/// Section réseau : routes puis voies ferrées, morceaux triés (identifiant, rang) ; aucune
/// si la tile n'en a pas.
fn enc_reseau(ct: &Cadre, niveau: i32) -> Res<Option<Section>> {
    let (d, r, i, cx, cy) = (ct.d, ct.r, ct.i, ct.cx, ct.cy);
    let mut e = Ecrivain::default();
    let mut rs: Vec<&Morceau> = r.routes[i].iter().collect();
    rs.sort_by_key(|m| (d.routes[m.src as usize].id, m.rang));
    e.varint(rs.len() as u64);
    let mut pid = 0u64;
    for mo in &rs {
        let ro = &d.routes[mo.src as usize];
        e.svarint(ro.id as i64 - pid as i64);
        pid = ro.id;
        e.varint(mo.rang as u64);
        e.u8(ro.nature);
        e.u8(ro.importance);
        e.u8(ro.pos_sol as u8);
        e.varint(ro.largeur_dm as u64);
        e.u8(ro.voies);
        e.u8(ro.sens);
        e.u8((ro.acces_vl & 0x3F) | (ro.fictif as u8) << 6 | (ro.urbain as u8) << 7);
        e.u8(ro.vitesse);
        e.varint(ro.poids_dt as u64);
        e.varint(ro.hauteur_dm as u64);
        e.varint(ro.largeur_r_dm as u64);
        e.u8(ro.classement);
        e.string(&ro.numero);
        for (t, s) in ro.cyclable {
            e.u8(t);
            e.u8(s);
        }
        e.u8(ro.bus);
        enc_marques(&mut e, &r.marquage.routes[mo.src as usize], mo);
        enc_ligne(&mut e, &mo.pts, cx, cy, ro.pos_sol != 0);
    }
    let mut vs: Vec<&Morceau> = r.voies[i].iter().collect();
    vs.sort_by_key(|m| (d.voies[m.src as usize].id, m.rang));
    e.varint(vs.len() as u64);
    let mut pid = 0u64;
    for mo in &vs {
        let v = &d.voies[mo.src as usize];
        e.svarint(v.id as i64 - pid as i64);
        pid = v.id;
        e.varint(mo.rang as u64);
        e.u8(v.nature);
        e.u8(v.pos_sol as u8);
        e.u8(v.electrifiee as u8);
        e.u8(v.voies);
        e.varint(dm(mo.debut));
        enc_ligne(&mut e, &mo.pts, cx, cy, v.pos_sol != 0);
    }
    if !rs.is_empty() || !vs.is_empty() {
        return Ok(Some(tuile::compresser(Sec::Network, &e.buf, niveau)?));
    }
    Ok(None)
}

/// Abscisse ou longueur en décimètres.
fn dm(v: f64) -> u64 {
    (v * 10.0).round().max(0.0) as u64
}

/// Marques d'un morceau de route : son abscisse, la longueur et les bouts du tronçon, les zones
/// de la ligne axiale qui touchent le morceau (C-09).
fn enc_marques(e: &mut Ecrivain, mq: &marquage::Marques, mo: &Morceau) {
    e.varint(dm(mo.debut));
    let total = dm(mq.longueur);
    e.varint(total);
    for b in &mq.bouts {
        e.varint(dm(b.marge).min(total));
        e.u8(b.marques);
    }
    let (a, z) = (mo.debut, mo.debut + longueur(&mo.pts));
    // En décimètres, disjointes et non vides (l'arrondi ne doit pas les faire se toucher).
    let mut zs: Vec<(u64, u64, u8)> = Vec::new();
    for x in mq.zones.iter().filter(|x| x.1 > a && x.0 < z) {
        let de = dm(x.0).max(zs.last().map_or(0, |p| p.1));
        let fin = dm(x.1).min(total);
        if fin > de {
            zs.push((de, fin, x.2));
        }
    }
    e.varint(zs.len() as u64);
    let mut fin = 0;
    for (de, a, genre) in zs {
        e.varint(de - fin);
        e.varint(a - de);
        e.u8(genre);
        fin = a;
    }
}

/// Section des ponts de la tile (tous ceux qu'elle touche, entiers), triés par identifiant ;
/// `sous_ponts` : les cases d'eau sous chacun ([`occupation`]).
fn enc_ponts(ct: &Cadre, sous_ponts: &[Vec<u32>], niveau: i32) -> Res<Section> {
    let mut e = Ecrivain::default();
    let ks = &ct.r.ponts_t[ct.i];
    e.varint(ks.len() as u64);
    for (&k, cases) in ks.iter().zip(sous_ponts) {
        let po = &ct.r.ponts[k as usize];
        e.varint(po.id);
        e.varint((po.longueur * 10.0).round() as u64);
        e.varint(po.largeur_dm as u64);
        e.u8(po.importance);
        e.u8(po.nature_route);
        e.varint(po.poids_dt as u64);
        e.u8(po.franchit);
        e.varint(po.routes as u64);
        e.varint(po.voies as u64);
        e.string(&po.toponyme);
        e.varint(po.portees.len() as u64);
        let mut pr = 0;
        for id in &po.portees {
            e.varint(id - pr);
            pr = *id;
        }
        enc_geom(&mut e, &po.geom, ct.cx, ct.cy);
        e.varint(po.tabliers.len() as u64);
        for t in &po.tabliers {
            e.varint(t.route);
            e.u8(t.nature);
            e.varint(t.largeur_dm as u64);
            enc_ligne(&mut e, &t.ligne, ct.cx, ct.cy, true);
        }
        e.varint(cases.len() as u64);
        let mut pr = 0;
        for &c in cases {
            e.varint(u64::from(c - pr));
            pr = c;
        }
    }
    tuile::compresser(Sec::Bridges, &e.buf, niveau)
}

/// Section des carrefours que la tile touche, entiers, triés par identifiant (C-09) ; aucune
/// si elle n'en a pas.
fn enc_carrefours(ct: &Cadre, niveau: i32) -> Res<Option<Section>> {
    let ks = &ct.r.carrefours_t[ct.i];
    if ks.is_empty() {
        return Ok(None);
    }
    let mut e = Ecrivain::default();
    e.varint(ks.len() as u64);
    let mut pid = 0u64;
    for &k in ks {
        let c = &ct.r.marquage.carrefours[k as usize];
        e.varint(c.id - pid);
        pid = c.id;
        e.u8(c.drapeaux);
        e.u8(c.niveau as u8);
        e.varint(c.contour.len() as u64);
        let (mut px, mut py) = (0i64, 0i64);
        for v in &c.contour {
            let (x, y) = (q(v[0], ct.cx), q(v[1], ct.cy));
            e.svarint(x - px);
            e.svarint(y - py);
            (px, py) = (x, y);
        }
    }
    Ok(Some(tuile::compresser(Sec::Junctions, &e.buf, niveau)?))
}

/// Section des communes : fragments (code, cases, habitants), puis la carte des fragments à
/// 2 m s'il y en a plusieurs, ou le masque de la mer s'il n'y en a qu'un, bordé de mer.
fn enc_communes(
    comm: &[u16],
    fr: &Fragments,
    mer: &Bitmap,
    cases_hors: usize,
    codes: &[u32],
    niveau: i32,
) -> Res<Section> {
    let frag_l = &fr.liste;
    let mut e = Ecrivain::default();
    e.varint(frag_l.len() as u64);
    for (k, c) in frag_l.iter().enumerate() {
        e.varint(codes[*c as usize] as u64);
        e.varint(fr.frag[c] as u64);
        e.varint(fr.hab[k] as u64);
    }
    if frag_l.len() > 1 {
        // Carte des fragments à 2 m (indice local, 255 = mer).
        let carte: Vec<u8> = comm
            .iter()
            .map(|&c| if c == u16::MAX { 255 } else { frag_l.iter().position(|&f| f == c).map_or(255, |k| k as u8) })
            .collect();
        e.buf.extend_from_slice(&carte);
    } else if frag_l.len() == 1 && cases_hors > 0 {
        e.buf.extend_from_slice(&mer.octets());
    }
    tuile::compresser(Sec::Communes, &e.buf, niveau)
}

/// Section des lieux de la tile ; aucune si elle n'en a pas.
fn enc_lieux(ct: &Cadre, niveau: i32) -> Res<Option<Section>> {
    let lieux: Vec<usize> = ct.r.lieux[ct.i].iter().map(|&k| k as usize).collect();
    if lieux.is_empty() {
        return Ok(None);
    }
    let mut e = Ecrivain::default();
    e.varint(lieux.len() as u64);
    for k in lieux {
        let l = &ct.d.lieux[k];
        e.u8(l.type_);
        e.varint(l.id);
        e.string(&l.nom);
        e.string(&l.detail);
        enc_geom(&mut e, &l.geom, ct.cx, ct.cy);
    }
    Ok(Some(tuile::compresser(Sec::Places, &e.buf, niveau)?))
}

// ------------------------------------------------------------ 7. Fusion

pub struct Fusion {
    pub base: Vec<u32>,
    pub accessible: Vec<bool>, // par racine
    pub uf: zone::UnionFind,
    pub composantes: usize,
    pub accessibles: usize,
    pub cases_accessibles: u64,
    pub cases_candidates: u64,
}

pub fn fusion(m: &Monde, p1: &[P1]) -> Fusion {
    let mut base = Vec::with_capacity(m.n());
    let mut n = 0u32;
    for x in p1 {
        base.push(n);
        n += x.resume.tailles.len() as u32;
    }
    let mut uf = zone::UnionFind::new(n as usize);
    for (i, t) in m.tiles.iter().enumerate() {
        if let Some(&e) = m.pos.get(&TileId { ix: t.ix + 1, iy: t.iy }) {
            for j in 0..zone::N {
                let (a, b) = (p1[i].resume.est[j], p1[e].resume.ouest[j]);
                if a != zone::AUCUNE && b != zone::AUCUNE {
                    uf.unir(base[i] + a, base[e] + b);
                }
            }
        }
        if let Some(&nn) = m.pos.get(&TileId { ix: t.ix, iy: t.iy + 1 }) {
            for k in 0..zone::N {
                let (a, b) = (p1[i].resume.nord[k], p1[nn].resume.sud[k]);
                if a != zone::AUCUNE && b != zone::AUCUNE {
                    uf.unir(base[i] + a, base[nn] + b);
                }
            }
        }
    }
    let mut taille = vec![0u64; n as usize];
    let mut route = vec![false; n as usize];
    for (i, x) in p1.iter().enumerate() {
        for (l, &s) in x.resume.tailles.iter().enumerate() {
            let r = uf.trouver(base[i] + l as u32) as usize;
            taille[r] += s as u64;
            route[r] |= x.resume.route[l];
        }
    }
    let plus_grande = (0..n as usize).max_by_key(|&k| (taille[k], std::cmp::Reverse(k))).unwrap_or(0);
    let accessible: Vec<bool> = (0..n as usize).map(|k| route[k] || k == plus_grande).collect();
    let mut composantes = 0;
    let mut accessibles = 0;
    let (mut ca, mut cc) = (0u64, 0u64);
    for k in 0..n as usize {
        if uf.p[k] == k as u32 {
            composantes += 1;
            cc += taille[k];
            if accessible[k] {
                accessibles += 1;
                ca += taille[k];
            }
        }
    }
    Fusion { base, accessible, uf, composantes, accessibles, cases_accessibles: ca, cases_candidates: cc }
}

// ------------------------------------------------------------ 8. Passe 2

pub struct Sortie {
    pub octets: Vec<u8>,
    pub tailles: Vec<(Sec, usize, usize)>,
    pub bati: StatBati,
    pub cours: u32,
    pub cours_percees: u32,
    pub cases_exclues: u32,
    pub cases_passages: u32,
    pub cases_zone: u32,
    pub ms: [f64; 3],
}

/// Zone finale d'une tile (toutes, halo compris : les portes en ont besoin).
pub struct Zone2 {
    pub franch: Bitmap,
    pub exclus: Bitmap,
    pub cases: Vec<u32>,
    pub cours: u32,
    pub cours_percees: u32,
    pub nex: u32,
    pub nzone: u32,
    pub ms: f64,
}

pub fn passe2_zone(i: usize, p1: &P1, f: &Fusion, racines: &[u32], p: &Params) -> Zone2 {
    let t0 = Instant::now();
    let mut cand = p1.franch.clone();
    for (m1, m2) in cand.mots.iter_mut().zip(&p1.mer.mots) {
        *m1 &= !m2;
    }
    let et = zone::etiqueter(&cand);
    let dans: Vec<bool> =
        (0..et.tailles.len()).map(|l| f.accessible[racines[(f.base[i] + l as u32) as usize] as usize]).collect();
    // Obstacles perçables : ni candidats, ni mer (bâti, murs).
    let mut obst = Bitmap::new(500);
    for k in 0..obst.mots.len() {
        obst.mots[k] = !cand.mots[k] & !p1.mer.mots[k];
    }
    let (cases, relie) = zone::percer(&et.lab, &dans, &et.tailles, &obst, p.cour_min, p.passage_max);
    let mut franch = p1.franch.clone();
    for &k in &cases {
        franch.set(k as usize % 500, k as usize / 500);
    }
    let mut exclus = Bitmap::new(500);
    let (mut nex, mut nzone) = (0u32, 0u32);
    for (k, &l) in et.lab.iter().enumerate().take(250_000) {
        if l == zone::AUCUNE {
            continue;
        }
        if dans[l as usize] || relie[l as usize] {
            nzone += 1;
        } else {
            exclus.set(k % 500, k / 500);
            nex += 1;
        }
    }
    let cours = (0..et.tailles.len()).filter(|&l| !dans[l] && et.tailles[l] >= p.cour_min).count() as u32;
    let cours_percees = relie.iter().filter(|x| **x).count() as u32;
    Zone2 { franch, exclus, cases, cours, cours_percees, nex, nzone, ms: ms(t0) }
}

#[derive(Default, Clone, Copy)]
pub struct StatBati {
    pub nettoyes: u32,
    pub vides: u32,
    pub portes: [u32; 4],
    pub sans_porte: u32,
    pub toit: u32,
    pub materiaux: u32,
}

/// Bâtiments possédés, triés par identifiant : attributs, porte, emprise.
fn enc_bati(t: TileId, i: usize, d: &Donnees, r: &Repartition, g: &portes::Grille) -> (Vec<u8>, StatBati) {
    let (cx, cy) = t.centre();
    let mut st = StatBati::default();
    let mut bats: Vec<&Batiment> = r.bat_p[i].iter().map(|&k| &d.batiments[k as usize]).collect();
    bats.sort_by_key(|b| b.id);
    let mut e = Ecrivain::default();
    e.varint(bats.len() as u64);
    let mut pid = 0u64;
    for b in &bats {
        let (polys, net) = emprise::quantifier(&b.polys, cx, cy);
        st.nettoyes += net as u32;
        st.vides += polys.iter().all(|p| p.first().is_none_or(|a| a.len() < 3)) as u32;
        let porte = portes::choisir(&polys, [b.cx - cx, b.cy - cy], g);
        match porte {
            Some(p) => st.portes[p.2 as usize] += 1,
            None => st.sans_porte += 1,
        }
        st.toit += b.toit_dm.is_some() as u32;
        st.materiaux += b.materiaux.is_some() as u32;
        e.varint(b.id - pid);
        pid = b.id;
        e.u8(b.nature);
        e.u8(b.usage1);
        e.u8(b.usage2);
        e.u8(b.leger as u8
            | (b.hauteur_dm.is_some() as u8) << 1
            | (b.etages.is_some() as u8) << 2
            | (b.logements.is_some() as u8) << 3
            | (b.toit_dm.is_some() as u8) << 4
            | (b.materiaux.is_some() as u8) << 5
            | (porte.is_some() as u8) << 6);
        for v in [b.hauteur_dm, b.etages, b.logements, b.toit_dm].into_iter().flatten() {
            e.varint(v as u64);
        }
        if let Some((m, to)) = b.materiaux {
            e.u8(m);
            e.u8(to);
        }
        if let Some((a, s, _)) = porte {
            e.varint(a as u64);
            e.varint(s as u64);
        }
        e.varint(polys.len() as u64);
        for poly in &polys {
            e.varint(poly.len() as u64);
            for a in poly {
                e.varint(a.len() as u64);
                let (mut px, mut py) = (0i64, 0i64);
                for v in a {
                    e.svarint(v[0] - px);
                    e.svarint(v[1] - py);
                    (px, py) = (v[0], v[1]);
                }
            }
        }
    }
    (e.buf, st)
}

#[allow(clippy::too_many_arguments)]
pub fn passe2(
    t: TileId,
    i: usize,
    m: &Monde,
    d: &Donnees,
    r: &Repartition,
    p1: &[P1],
    sections: Vec<Section>,
    z2: &[Zone2],
    rel: &BTreeMap<TileId, depot::ReliefTile>,
    p: &Params,
) -> Res<Sortie> {
    let t0 = Instant::now();
    let (x, z) = (&p1[i], &z2[i]);
    let mut sections = sections;
    let mut e = Ecrivain::default();
    e.u8(!z.exclus.vide() as u8);
    if !z.exclus.vide() {
        e.buf.extend_from_slice(&z.exclus.octets());
    }
    e.varint(z.cases.len() as u64);
    let mut pk = 0u32;
    for &k in &z.cases {
        e.varint((k - pk) as u64);
        pk = k;
    }
    sections.push(tuile::compresser(Sec::Zone, &e.buf, p.niveau)?);
    sections.push(tuile::compresser(Sec::Passable, &z.franch.octets(), p.niveau)?);
    let mut bati = StatBati::default();
    if x.nb_bat > 0 {
        let v: [Option<portes::Vue>; 9] = std::array::from_fn(|k| {
            let j = *m.pos.get(&TileId { ix: t.ix + k as i32 % 3 - 1, iy: t.iy + k as i32 / 3 - 1 })?;
            Some(portes::Vue { franch: &z2[j].franch, exclus: &z2[j].exclus, hors: &p1[j].mer, rues: &p1[j].rues })
        });
        let (b, st) = enc_bati(t, i, d, r, &portes::grille(&v));
        bati = st;
        sections.push(tuile::compresser(Sec::Buildings, &b, p.niveau)?);
    }
    let ms_zone = ms(t0) + z.ms;

    let t0 = Instant::now();
    let mut flags = 0u8;
    if x.cases_hors < 250_000 {
        flags |= 1;
    }
    if x.cases_mer > 0 {
        flags |= 2;
    }
    if x.cases_hors > x.cases_mer {
        flags |= 8;
    }
    if let Some(b) = rel.get(&t) {
        flags |= 4 | b.stat.source() << 4;
        let m2 = 501usize * 501;
        let brut = |z: &[u8], max: usize| zstd::bulk::decompress(z, max).map(|v| v.len()).ctx("relief : décompression");
        sections.push(Section { id: Sec::Relief, raw_len: brut(&b.base, 16 + 7 * m2)?, data: b.base.clone() });
        if let Some(f) = &b.fin {
            sections.push(Section { id: Sec::Relief1m, raw_len: brut(f, 2 + 2 * 1001 * 1001)?, data: f.clone() });
        }
    }
    let ms_rel = ms(t0);

    let t0 = Instant::now();
    sections.sort_by_key(|s| s.id);
    let ent = Entete {
        ix: t.ix,
        iy: t.iy,
        zone: p.zone,
        flags,
        built_share: (x.part_bati * 65535.0).round() as u16,
        inhabitants: x.habitants,
        buildings: x.nb_bat,
    };
    let octets = tuile::assembler(&ent, &sections);
    let tailles = sections.iter().map(|s| (s.id, s.raw_len, s.data.len())).collect();
    let ms_ass = ms(t0);
    Ok(Sortie {
        octets,
        tailles,
        bati,
        cours: z.cours,
        cours_percees: z.cours_percees,
        cases_exclues: z.nex,
        cases_passages: z.cases.len() as u32,
        cases_zone: z.nzone,
        ms: [ms_zone, ms_rel, ms_ass],
    })
}

// ------------------------------------------------------------ Exécution complète

/// Population répartie sur les bâtiments et les points, et carreaux INSEE lus (dans la
/// zone, dans le fichier ; zéro sans carreaux).
pub struct Population {
    pub rep: Option<crate::population::Repartition>,
    pub carreaux_lus: usize,
    pub carreaux_total: usize,
}

/// Paquets écrits : leur nombre et leur taille totale.
pub struct PaquetsEcrits {
    pub nombre: usize,
    pub octets: u64,
}

pub fn executer(p: &Params) -> Res<()> {
    let mut et = Etapes::new();
    std::fs::create_dir_all(&p.sortie)?;
    let dossier_paquets = p.sortie.join("paquets");
    let _ = std::fs::remove_dir_all(&dossier_paquets);
    std::fs::create_dir_all(&dossier_paquets)?;

    // 1. Lecture.
    let (d, cotes) = lire_entrees(p)?;
    et.fin("lecture");
    annoncer_lecture(&d);

    // 2. Inventaire.
    let m = inventaire(&d, &cotes, p)?;
    let nprop = m.propre.iter().filter(|x| **x).count();
    et.fin("inventaire");
    eprintln!("  {} tiles du département, {} de halo", nprop, m.n() - nprop);

    // 3. Population.
    let pop = repartir_population(p, &d, &m)?;
    et.fin("population");
    let vide = HashMap::new();
    let hab_bat = pop.rep.as_ref().map(|r| &r.par_bat).unwrap_or(&vide);

    // 4. Répartition.
    let r = repartir(&d, &m, pop.rep.as_ref().map(|r| r.points.as_slice()).unwrap_or(&[]));
    let codes: Vec<u32> = d.communes.iter().map(|c| code_num(&c.code)).collect();
    let mairies = mairies(&d, &m, &r);
    et.fin("repartition");

    // 5. Relief.
    let dep = match &p.relief {
        Some(r) => depot::Depot::ouvrir(r, p.zone)?,
        None => depot::Depot::default(),
    };
    let propres: Vec<TileId> = m.tiles.iter().zip(&m.propre).filter(|x| *x.1).map(|x| *x.0).collect();
    let rel = depot::calculer(&dep, &propres, p.relief_q, p.niveau)?;
    et.fin("relief");
    eprintln!("  {} tiles avec relief ; sources {}", rel.len(), dep.sources());

    // 6. Passe 1.
    let mut p1: Vec<P1> = m
        .tiles
        .par_iter()
        .enumerate()
        .map(|(i, &t)| {
            let mut x = passe1(t, i, &d, &r, p, hab_bat, &codes, &m.etranger[i])?;
            if !m.propre[i] {
                x.sections = Vec::new(); // le halo ne sert qu'aux raccords
            }
            Ok(x)
        })
        .collect::<Res<_>>()?;
    et.fin("passe1");

    // 7. Fusion de la zone.
    let fu = fusion(&m, &p1);
    et.fin("fusion");
    eprintln!(
        "  zone : {} composantes, {} accessibles ; {:.1} % des cases libres",
        fu.composantes,
        fu.accessibles,
        100.0 * fu.cases_accessibles as f64 / fu.cases_candidates.max(1) as f64
    );

    // 8. Passe 2 (tiles du département seulement).
    let racines = racines(&fu);
    let z2: Vec<Zone2> = p1.par_iter().enumerate().map(|(i, x)| passe2_zone(i, x, &fu, &racines, p)).collect();
    et.fin("passe2-zone");
    let secs: Vec<Vec<Section>> = p1.iter_mut().map(|x| std::mem::take(&mut x.sections)).collect();
    let sorties: Vec<Option<Sortie>> = secs
        .into_par_iter()
        .enumerate()
        .map(|(i, s)| m.propre[i].then(|| passe2(m.tiles[i], i, &m, &d, &r, &p1, s, &z2, &rel, p)).transpose())
        .collect::<Res<_>>()?;
    drop(z2);
    et.fin("passe2");

    // 9. Écriture des paquets, puis du fichier global des communes, haché avec eux.
    let (paquets, mut h) = ecrire_paquets(&m, &sorties, &dossier_paquets)?;
    let communes = rapports::communes(p, &d, &m, &p1, &mairies)?;
    h.update(&communes.bin);
    let empreinte = h.finalize();
    et.fin("ecriture");

    // ------------------------------------------------ Rapports
    let total_s = et.t0.elapsed().as_secs_f64();
    let rss = crate::mesure::rss_max_mo();
    eprintln!(
        "total {:.1} s, mémoire max {:.0} Mo, paquets {:.1} Mo, empreinte {}",
        total_s,
        rss,
        paquets.octets as f64 / 1e6,
        empreinte.to_hex()
    );
    rapports::ecrire(&rapports::Bilan {
        p,
        d: &d,
        m: &m,
        r: &r,
        pop: &pop,
        dep: &dep,
        rel: &rel,
        p1: &p1,
        fu: &fu,
        sorties: &sorties,
        paquets: &paquets,
        communes: &communes,
        et: &et,
        empreinte: &empreinte,
        nprop,
        total_s,
        rss,
    })
}

/// Étape de lecture : la BD TOPO ; avec la référence nationale, ses communes proches
/// remplacent celles de la BD TOPO, et ses côtes proches sont gardées.
fn lire_entrees(p: &Params) -> Res<(Donnees, Vec<Ligne>)> {
    let mut d = objets::lire(&p.gpkg)?;
    let dep = match &p.relief {
        Some(r) => depot::Depot::ouvrir(r, p.zone)?,
        None => depot::Depot::default(),
    };
    let mut sonde = dep.sonde();
    let b = crate::altitudes::combler(&mut d.routes, &mut d.voies, |x, y| sonde.altitude(x, y));
    eprintln!(
        "  altitudes inconnues : {} tronçons, {} points comblés ; sans altitude : {} tronçons, dont {} sur ouvrage",
        b.troncons, b.points, b.sans_altitude, b.ouvrages_sans_altitude
    );
    let mut cotes = Vec::new();
    if let Some(n) = &p.national {
        // Communes de la référence nationale : celles du département et des
        // alentours (assez loin pour attribuer les tiles de mer).
        let n = crate::national::lire(n)?;
        let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for c in n.communes.iter().filter(|c| c.dept == p.dept) {
            let x = bbox_polys(&c.polys);
            b = [b[0].min(x[0]), b[1].min(x[1]), b[2].max(x[2]), b[3].max(x[3])];
        }
        let mg = 2.0 * p.mer_km * 1000.0 + 4000.0;
        let pres = |x: [f64; 4]| x[0] < b[2] + mg && x[2] > b[0] - mg && x[1] < b[3] + mg && x[3] > b[1] - mg;
        d.communes = n.communes.into_iter().filter(|c| pres(bbox_polys(&c.polys))).collect();
        cotes = n.cotes.into_iter().filter(|l| pres(bbox_ligne(l))).collect();
        if !d.communes.iter().any(|c| c.dept == p.dept) {
            return Err(format!("département {} absent de la référence nationale", p.dept).into());
        }
    }
    Ok((d, cotes))
}

/// Nombre d'objets lus, par couche.
fn annoncer_lecture(d: &Donnees) {
    eprintln!(
        "  {} bâtiments ({} écartés), {} routes, {} voies, {} constructions, {} végétation, {} haies, {} eaux, {} communes, {} lieux",
        d.batiments.len(),
        d.bat_ecartes,
        d.routes.len(),
        d.voies.len(),
        d.constructions.len(),
        d.vegetation.len(),
        d.haies.len(),
        d.eaux_surf.len() + d.eaux_lin.len(),
        d.communes.len(),
        d.lieux.len()
    );
}

/// Étape de la population : carreaux INSEE de 200 m (lus dans la boîte des tiles, en
/// LAEA, avec 2 km de marge), sinon de 1 km, répartis sur les bâtiments ; sans carreaux,
/// population communale de la BD TOPO.
fn repartir_population(p: &Params, d: &Donnees, m: &Monde) -> Res<Population> {
    let conv = Laea2L93::new();
    let (rep_pop, carreaux_lus, carreaux_total) = match &p.insee200 {
        Some(c) => {
            let (Some(premiere), Some(derniere)) = (m.tiles.first(), m.tiles.last()) else {
                return Err("aucune tile à produire".into());
            };
            let (xa, ya) = (premiere.x0(), m.tiles.iter().map(|t| t.y0()).fold(f64::MAX, f64::min));
            let (xb, yb) = (derniere.x0() + 1000.0, m.tiles.iter().map(|t| t.y0()).fold(f64::MIN, f64::max) + 1000.0);
            let mut bl = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for (x, y) in [(xa, ya), (xa, yb), (xb, ya), (xb, yb)] {
                let (lat, lon) = conv.l93.inverse(x, y);
                let (e, n) = conv.laea.avant(lat, lon);
                bl = [bl[0].min(e), bl[1].min(n), bl[2].max(e), bl[3].max(n)];
            }
            let (car, total) =
                crate::population::lire_200m(c, [bl[0] - 2000.0, bl[1] - 2000.0, bl[2] + 2000.0, bl[3] + 2000.0])?;
            let n = car.len();
            (Some(crate::population::repartir(&car, &d.batiments, Some(&conv))), n, total)
        }
        None => match &p.insee1k {
            Some(c) => {
                let car = crate::population::lire_1km(c)?;
                let n = car.len();
                (Some(crate::population::repartir(&car, &d.batiments, None)), n, n)
            }
            None => (Some(crate::population::par_commune(&d.communes, &p.dept, &d.batiments)), 0, 0),
        },
    };
    Ok(Population { rep: rep_pop, carreaux_lus, carreaux_total })
}

/// Racine de chaque composante de la zone : l'union-find est compressée au préalable
/// (chaque nœud pointe sur sa racine), pour être partagée en lecture seule par la passe 2.
fn racines(fu: &Fusion) -> Vec<u32> {
    let mut uf = zone::UnionFind { p: fu.uf.p.clone() };
    for k in 0..uf.p.len() as u32 {
        uf.trouver(k);
    }
    uf.p.clone()
}

/// Écriture des paquets (tiles regroupées par bloc, triées par ligne) ; renvoie aussi le
/// hachage des tiles en ordre de tile, que le fichier des communes complète.
fn ecrire_paquets(m: &Monde, sorties: &[Option<Sortie>], dossier: &Path) -> Res<(PaquetsEcrits, blake3::Hasher)> {
    let mut blocs: BTreeMap<(i32, i32), Vec<(TileId, usize)>> = BTreeMap::new();
    for (i, t) in m.tiles.iter().enumerate() {
        if sorties[i].is_some() {
            blocs.entry(tuile::bloc(*t)).or_default().push((*t, i));
        }
    }
    let mut empreintes = Vec::new();
    let mut taille_paquets = 0u64;
    for ((bx, by), ts) in &blocs {
        let mut v: Vec<(TileId, &[u8])> =
            ts.iter().filter_map(|(t, i)| sorties[*i].as_ref().map(|s| (*t, s.octets.as_slice()))).collect();
        v.sort_by_key(|(t, _)| (t.iy, t.ix));
        let pq = tuile::paquet(&v);
        taille_paquets += pq.len() as u64;
        std::fs::write(dossier.join(format!("bloc_x{bx}_y{by}.p07")), &pq)?;
        for (t, b) in v {
            empreintes.push((t, blake3::hash(b)));
        }
    }
    empreintes.sort_by_key(|(t, _)| *t);
    let mut h = blake3::Hasher::new();
    for (t, e) in &empreintes {
        h.update(&t.ix.to_le_bytes());
        h.update(&t.iy.to_le_bytes());
        h.update(e.as_bytes());
    }
    Ok((PaquetsEcrits { nombre: blocs.len(), octets: taille_paquets }, h))
}
