//! Ponts (B-03, C-09) : ce que chaque ouvrage « Pont » de la BD TOPO porte et franchit, ses
//! tabliers et l'eau dessous, et les tiles qui le rangent.
//!
//! Un tablier par tronçon porté, route ou voie ferrée : l'emprise de l'ouvrage n'a pas
//! d'altitude, seul le tronçon donne la courbe et la hauteur de l'ouvrage.

use std::collections::{BTreeMap, BTreeSet};

use beta1_common::tile::codes::{DECK_RAILWAY, OCC_SALT, OCC_SEA, OCC_WATER};
use rayon::prelude::*;

use crate::geo::TileId;
use crate::gpkg::{Geom, Ligne, dans_poly, longueur};
use crate::objets::Donnees;
use crate::rangement::{Monde, bbox_ligne, bbox_polys, ranger, tiles_de};
use crate::tabliers::{self, Coupe, Tablier};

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
    /// Tronçons de route puis voies ferrées portés, leur axe entier (C-09).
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
            bits |= if e.classe == 2 { OCC_SALT } else { OCC_WATER };
        }
    }
    if bits == 0
        && v.eaux_l[i]
            .iter()
            .any(|&k| dist_seg(p, &d.eaux_lin[k as usize].ligne) <= d.eaux_lin[k as usize].demi.max(1.0))
    {
        bits |= OCC_WATER;
    }
    if m.dist_cote_km[i] < PONT_SUR_LA_MER_KM {
        let dans = |k: &u32| {
            let b = v.boites_communes[*k as usize];
            p[0] >= b[0] && p[0] <= b[2] && p[1] >= b[1] && p[1] <= b[3] && dans_poly(p, &d.communes[*k as usize].polys)
        };
        let (a, b) = (((p[0] - t.x0()) / 100.0) as usize, ((p[1] - t.y0()) / 100.0) as usize);
        if !v.communes[i].iter().any(dans) && !m.etranger[i][b.min(9) * 10 + a.min(9)] {
            bits |= OCC_SEA;
        }
    }
    bits
}

/// Ponts : un ouvrage « Pont » ; routes et voies ferrées dessus (position ≥ 1, à moins de
/// 5 m), ce qu'il franchit (eau, route ou voie au sol, à moins de 3 m).
pub fn ponts(
    d: &Donnees,
    m: &Monde,
    eaux_l: &[Vec<u32>],
    eaux_s: &[Vec<u32>],
    communes: &[Vec<u32>],
) -> Vec<Option<Pont>> {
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
            tabliers_v.push(Tablier {
                route: vo.id,
                nature: DECK_RAILWAY,
                largeur_dm: u16::from(vo.voies.max(1)),
                ligne: vo.ligne.clone(),
            });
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
pub fn ranger_ponts(m: &Monde, ponts_v: Vec<Option<Pont>>) -> (Vec<Pont>, Vec<Vec<u32>>, BTreeMap<String, u64>) {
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
