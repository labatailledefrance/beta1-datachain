//! Marques déduites des routes et surfaces des carrefours (C-09, porté de P-28).
//!
//! Le client trace les marquages longitudinaux d'après les champs de chaque tronçon ; ce qui
//! demande de voir plus loin qu'une tile se calcule ici, sur tout le graphe du département :
//!
//! - les **carrefours** : nœuds où se rejoignent au moins trois tronçons ; deux carrefours
//!   reliés par un tronçon court (chaussées séparées qui se croisent) n'en font qu'un. Chaque
//!   carrefour a une surface de chaussée sans marquage (enveloppe convexe de ses branches) ;
//! - les **bouts** de chaque branche : longueur sans marquage longitudinal (la surface du
//!   carrefour) et marques transversales : feux, STOP ou cédez-le-passage là où l'on arrive et
//!   où des trajets se croisent (`Regle`), un passage piéton par branche ;
//! - les **zones** de la ligne axiale des routes à double sens hors agglomération : continue
//!   où la visibilité ne permet pas de dépasser, annonce avant et après (IISR, 7e partie,
//!   art. 115 et 116).
//!
//! Les règles sont celles du prototype P-28 ; leurs nombres (largeurs par défaut, distances)
//! sont ceux de la chaîne, qui ignore les mods : les nombres d'affichage vivent dans `base`.

use std::collections::HashMap;

use rayon::prelude::*;

use beta1_common::tile::codes::{
    JUNCTION_ROUNDABOUT, JUNCTION_SIGNALS, MARK_CROSSING, MARK_GIVE_WAY, MARK_SIGNALS, MARK_STOP, ZONE_SOLID,
    ZONE_WARNING,
};

use crate::altitudes::{INCONNUE, cle};
use crate::gpkg::{Ligne, longueur};
use crate::objets::Route;

/// Deux carrefours reliés par un tronçon plus court (m) n'en font qu'un.
const REGROUPEMENT: f64 = 25.0;
/// En deçà (m), un tronçon ne porte aucune marque transversale.
const COURT: f64 = 25.0;
/// Accotement de part et d'autre de la chaussée (m).
const ACCOTEMENT: f64 = 0.8;
/// La surface d'un carrefour dépasse sa plus grande demi-largeur de tant (m).
const DEGAGEMENT: f64 = 1.5;
/// Écart des points d'un tronçon pour la visibilité (m).
const PAS: f64 = 2.0;
/// Demi-fenêtre du lissage du profil en long (m).
const LISSAGE: f64 = 14.0;
/// Une zone continue plus courte est allongée à cette longueur (m), centrée.
const ZONE_MIN: f64 = 50.0;
/// Œil et objet au-dessus de la chaussée (m).
const OEIL: f64 = 1.0;
/// Écart latéral au-delà de la chaussée qui masque la vue dans un virage (m) : haies, talus.
const ECART_VUE: f64 = 1.0;

/// Bout d'un tronçon.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bout {
    /// Longueur sans marquage longitudinal depuis le bout (m).
    pub marge: f64,
    /// Marques transversales (bits `MARK_*`).
    pub marques: u8,
}

/// Marques d'un tronçon entier.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marques {
    /// Longueur du tronçon (m).
    pub longueur: f64,
    /// Début, fin.
    pub bouts: [Bout; 2],
    /// Zones de la ligne axiale : (début, fin, genre) en abscisse (m), triées, disjointes.
    pub zones: Vec<(f64, f64, u8)>,
}

/// Un carrefour.
#[derive(Clone, Debug, PartialEq)]
pub struct Carrefour {
    /// Identifiant : position de son plus petit nœud (x et y au décimètre, 32 bits chacun).
    pub id: u64,
    /// Bits `JUNCTION_*`.
    pub drapeaux: u8,
    /// Position par rapport au sol de ses tronçons (la plus haute).
    pub niveau: i8,
    /// Contour de la surface, sens direct.
    pub contour: Vec<[f64; 2]>,
}

/// Ce que [`marquer`] a trouvé.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bilan {
    pub carrefours: usize,
    pub regroupes: usize,
    pub feux: usize,
    pub stops: usize,
    pub cedez: usize,
    pub passages: usize,
    pub routes_avec_zones: usize,
}

/// Marques de toutes les routes (même indice) et carrefours, triés par identifiant.
pub struct Marquage {
    pub routes: Vec<Marques>,
    pub carrefours: Vec<Carrefour>,
    pub bilan: Bilan,
}

/// Largeur de chaussée (m) : celle de la BD TOPO, sinon selon la nature (comme le client).
pub fn largeur(r: &Route) -> f64 {
    if r.largeur_dm > 0 {
        return (f64::from(r.largeur_dm) / 10.0).max(2.5);
    }
    match r.nature {
        0 | 1 => 7.0,
        3 => 4.0,
        5 | 6 => 3.0,
        _ => 5.0,
    }
}

/// Un tronçon qui fait partie du graphe des carrefours : une chaussée, ni fictive ni sous terre.
fn retenue(r: &Route) -> bool {
    !r.fictif && r.pos_sol >= 0 && r.nature <= 6 && r.ligne.len() >= 2
}

/// Point à l'abscisse `s` (m) d'une ligne, et la direction du segment qui le porte.
fn point_a(l: &Ligne, s: f64) -> ([f64; 2], [f64; 2]) {
    let mut reste = s.max(0.0);
    for w in l.windows(2) {
        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
        let d = dx.hypot(dy);
        if d <= 0.0 {
            continue;
        }
        if reste <= d {
            let t = reste / d;
            return ([w[0][0] + dx * t, w[0][1] + dy * t], [dx / d, dy / d]);
        }
        reste -= d;
    }
    let n = l.len();
    let (a, b) = (l[n.saturating_sub(2)], l[n - 1]);
    let d = (b[0] - a[0]).hypot(b[1] - a[1]).max(1e-9);
    ([b[0], b[1]], [(b[0] - a[0]) / d, (b[1] - a[1]) / d])
}

/// Enveloppe convexe, sens direct (chaîne monotone d'Andrew).
fn enveloppe(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let croix = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    let mut h: Vec<[f64; 2]> = Vec::with_capacity(2 * pts.len());
    for passe in 0..2 {
        let debut = h.len();
        let it: Box<dyn Iterator<Item = &[f64; 2]>> =
            if passe == 0 { Box::new(pts.iter()) } else { Box::new(pts.iter().rev()) };
        for &p in it {
            while h.len() >= debut + 2 && croix(h[h.len() - 2], h[h.len() - 1], p) <= 0.0 {
                h.pop();
            }
            h.push(p);
        }
        h.pop();
    }
    h
}

/// Union-find sur les nœuds.
fn racine(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Calcule marques et carrefours.
pub fn marquer(routes: &[Route]) -> Marquage {
    let mut sortie: Vec<Marques> =
        routes.iter().map(|r| Marques { longueur: longueur(&r.ligne), ..Marques::default() }).collect();
    // Nœuds : bouts des tronçons retenus, dans l'ordre des tronçons.
    let mut par_cle: HashMap<(i64, i64), Vec<(u32, usize)>> = HashMap::new();
    for (k, r) in routes.iter().enumerate().filter(|(_, r)| retenue(r)) {
        par_cle.entry(cle(r.ligne[0])).or_default().push((k as u32, 0));
        par_cle.entry(cle(r.ligne[r.ligne.len() - 1])).or_default().push((k as u32, 1));
    }
    let mut cles: Vec<(i64, i64)> = par_cle.keys().copied().collect();
    cles.sort_unstable();
    let indice: HashMap<(i64, i64), usize> = cles.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    let bouts: Vec<&Vec<(u32, usize)>> = cles.iter().map(|c| &par_cle[c]).collect();
    let carrefour = |n: usize| bouts[n].len() >= 3;
    let noeud_du = |k: u32, e: usize| {
        let l = &routes[k as usize].ligne;
        indice[&cle(if e == 0 { l[0] } else { l[l.len() - 1] })]
    };

    // Regroupement des carrefours reliés par un tronçon court (hors giratoire).
    let mut parent: Vec<usize> = (0..cles.len()).collect();
    for (k, _) in routes.iter().enumerate().filter(|(_, r)| retenue(r) && r.nature != 4) {
        let (a, b) = (noeud_du(k as u32, 0), noeud_du(k as u32, 1));
        if a != b && carrefour(a) && carrefour(b) && sortie[k].longueur < REGROUPEMENT {
            let (ra, rb) = (racine(&mut parent, a), racine(&mut parent, b));
            parent[ra.max(rb)] = ra.min(rb);
        }
    }
    let mut groupes: Vec<Vec<usize>> = vec![Vec::new(); cles.len()];
    for n in (0..cles.len()).filter(|&n| carrefour(n)) {
        let r = racine(&mut parent, n);
        groupes[r].push(n);
    }

    let mut bilan = Bilan::default();
    let mut carrefours = Vec::new();
    let longueurs: Vec<f64> = sortie.iter().map(|m| m.longueur).collect();
    let graphe = Graphe { routes, longueurs: &longueurs, bouts: &bouts, cles: &cles };
    for membres in groupes.iter().filter(|g| !g.is_empty()) {
        let Some(c) = carrefour_de(&graphe, &noeud_du, membres, &mut sortie, &mut bilan) else {
            continue;
        };
        carrefours.push(c);
    }
    carrefours.sort_by_key(|c| c.id);
    bilan.carrefours = carrefours.len();

    // Zones de la ligne axiale, tronçon par tronçon.
    let zones: Vec<Vec<(f64, f64, u8)>> = routes
        .par_iter()
        .map(|r| {
            let double_sens_rase_campagne = r.sens == 0 && !r.urbain && r.nature <= 2;
            if retenue(r) && double_sens_rase_campagne { zones_de(r) } else { Vec::new() }
        })
        .collect();
    for (m, z) in sortie.iter_mut().zip(zones) {
        bilan.routes_avec_zones += usize::from(!z.is_empty());
        m.zones = z;
    }
    Marquage { routes: sortie, carrefours, bilan }
}

/// Le graphe des carrefours : tronçons, leurs longueurs, et les nœuds (clés triées, bouts).
struct Graphe<'a> {
    routes: &'a [Route],
    longueurs: &'a [f64],
    bouts: &'a [&'a Vec<(u32, usize)>],
    cles: &'a [(i64, i64)],
}

/// Natures de tronçon (code de la BD TOPO) que les règles distinguent.
const AUTOROUTIER: u8 = 0;
const BRETELLE: u8 = 3;
const GIRATOIRE: u8 = 4;

/// Le tronçon amène du monde à son bout `e` (0 : son début) : un sens unique n'arrive qu'à l'un des deux.
fn arrive(r: &Route, e: usize) -> bool {
    r.sens != [1, 2][e]
}

/// On quitte le carrefour par le bout `e` du tronçon.
fn part(r: &Route, e: usize) -> bool {
    r.sens != [2, 1][e]
}

/// Ce qui règle un carrefour.
struct Regle {
    /// Importance de sa plus grande route, bretelles à part : une bretelle porte celle de la voie
    /// rapide qu'elle quitte, et cède pourtant à la rue où elle débouche.
    importance: u8,
    /// Des bretelles y rejoignent une route.
    bretelles: bool,
    giratoire: bool,
    feux: bool,
    /// On y arrive par deux branches au moins : à la fourche d'une sortie, personne ne cède.
    conflit: bool,
    /// On n'en sort que par une branche : on s'y insère, sans s'arrêter.
    insertion: bool,
}

impl Regle {
    fn new(branches: &[(&Route, usize)], giratoire: bool, urbain: bool) -> Regle {
        let compte = |f: &dyn Fn(&(&Route, usize)) -> bool| branches.iter().filter(|b| f(b)).count();
        let bretelles = compte(&|(r, _)| r.nature == BRETELLE);
        let des_routes = bretelles < branches.len();
        let routes = branches.iter().filter(|(r, _)| !des_routes || r.nature != BRETELLE);
        let conflit = compte(&|(r, e)| arrive(r, *e)) >= 2;
        let insertion = compte(&|(r, e)| part(r, *e)) <= 1;
        // Feux : de grandes rues qui se croisent, pas les voies d'un échangeur.
        let echangeur = compte(&|(r, _)| matches!(r.nature, AUTOROUTIER | BRETELLE)) == branches.len();
        let grandes = compte(&|(r, _)| r.importance <= 3) >= 3;
        Regle {
            importance: routes.map(|(r, _)| r.importance).min().unwrap_or(u8::MAX),
            bretelles: bretelles > 0 && des_routes,
            giratoire,
            feux: urbain && grandes && conflit && !insertion && !giratoire && !echangeur,
            conflit,
            insertion,
        }
    }

    /// Marques au bout `e` d'une branche. Là où l'on arrive : feux au croisement de grandes rues ;
    /// sinon la route la moins importante cède le passage, comme une bretelle et comme qui entre dans
    /// un giratoire (STOP face à une route de premier rang, hors agglomération, sauf à s'insérer). Un
    /// passage piéton par branche en agglomération. L'anneau d'un giratoire n'en porte aucune.
    fn marques(&self, r: &Route, e: usize) -> u8 {
        if r.nature == GIRATOIRE {
            return 0;
        }
        let cede = r.importance > self.importance || (self.bretelles && r.nature == BRETELLE);
        let mut m = if !self.conflit || !arrive(r, e) {
            0
        } else if self.feux {
            MARK_SIGNALS
        } else if self.giratoire {
            MARK_GIVE_WAY
        } else if cede {
            if self.importance <= 2 && !r.urbain && !self.insertion { MARK_STOP } else { MARK_GIVE_WAY }
        } else {
            0
        };
        if r.urbain && largeur(r) >= 5.0 && r.nature == 2 {
            m |= MARK_CROSSING;
        }
        m
    }
}

/// Un carrefour (ses nœuds), ses branches et leurs bouts ; aucun s'il a moins de trois branches.
fn carrefour_de(
    g: &Graphe,
    noeud_du: &impl Fn(u32, usize) -> usize,
    membres: &[usize],
    sortie: &mut [Marques],
    bilan: &mut Bilan,
) -> Option<Carrefour> {
    let (routes, longueurs) = (g.routes, g.longueurs);
    let dans = |n: usize| membres.contains(&n);
    let attaches: Vec<(u32, usize)> = membres.iter().flat_map(|&n| g.bouts[n].iter().copied()).collect();
    let interne = |k: u32| dans(noeud_du(k, 0)) && dans(noeud_du(k, 1)) && longueurs[k as usize] < REGROUPEMENT;
    let branches: Vec<(u32, usize)> = attaches.iter().copied().filter(|&(k, _)| !interne(k)).collect();
    if branches.len() < 3 {
        return None;
    }
    let route = |k: u32| &routes[k as usize];
    let demi = attaches.iter().map(|&(k, _)| largeur(route(k)) / 2.0).fold(0.0, f64::max);
    let urbain = attaches.iter().any(|&(k, _)| route(k).urbain);
    let giratoire = attaches.iter().any(|&(k, _)| route(k).nature == GIRATOIRE);
    let vues: Vec<(&Route, usize)> = branches.iter().map(|&(k, e)| (route(k), e)).collect();
    let regle = Regle::new(&vues, giratoire, urbain);
    let marge = demi + DEGAGEMENT;
    let mut points = Vec::new();
    for &(k, e) in &branches {
        let r = route(k);
        let total = longueurs[k as usize];
        let m = if total >= COURT { regle.marques(r, e) } else { 0 };
        bilan.feux += usize::from(m & MARK_SIGNALS != 0);
        bilan.stops += usize::from(m & MARK_STOP != 0);
        bilan.cedez += usize::from(m & MARK_GIVE_WAY != 0);
        bilan.passages += usize::from(m & MARK_CROSSING != 0);
        let b = &mut sortie[k as usize].bouts[e];
        b.marge = b.marge.max(marge.min(total));
        b.marques |= m;
        // Coupes de la chaussée au bout et à la marge : elles bornent la surface, qui recouvre les
        // accotements qu'elle traverse.
        let bord = largeur(r) / 2.0;
        for s in [0.0, marge.min(total)] {
            let (p, t) = point_a(&r.ligne, if e == 0 { s } else { total - s });
            points.extend([[p[0] - t[1] * bord, p[1] + t[0] * bord], [p[0] + t[1] * bord, p[1] - t[0] * bord]]);
        }
    }
    // Tronçons internes : sans marquage, leurs bords dans la surface.
    for &(k, _) in attaches.iter().filter(|&&(k, e)| e == 0 && interne(k)) {
        let r = route(k);
        sortie[k as usize].bouts = [Bout { marge: longueurs[k as usize], marques: 0 }; 2];
        let bord = largeur(r) / 2.0;
        for w in r.ligne.windows(2) {
            let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
            let d = dx.hypot(dy).max(1e-9);
            let (nx, ny) = (-dy / d * bord, dx / d * bord);
            for p in [w[0], w[1]] {
                points.extend([[p[0] + nx, p[1] + ny], [p[0] - nx, p[1] - ny]]);
            }
        }
    }
    let contour = enveloppe(points);
    if contour.len() < 3 {
        return None;
    }
    bilan.regroupes += usize::from(membres.len() > 1);
    let (x, y) = membres.iter().map(|&n| g.cles[n]).min().unwrap_or_default();
    let niveau = attaches.iter().map(|&(k, _)| route(k).pos_sol).max().unwrap_or(0);
    let drapeaux = if giratoire { JUNCTION_ROUNDABOUT } else { 0 } | if regle.feux { JUNCTION_SIGNALS } else { 0 };
    Some(Carrefour { id: (x as u32 as u64) << 32 | y as u32 as u64, drapeaux, niveau, contour })
}

/// Distance de visibilité Δ (m) et longueur d'annonce L (m) pour la V15 `v` (km/h),
/// interpolées (IISR 7e partie, art. 115-1 D et 115-3).
fn delta_et_annonce(v: f64) -> (f64, f64) {
    const T: [(f64, f64, f64); 7] = [
        (40.0, 40.0, 39.0),
        (50.0, 60.0, 39.0),
        (60.0, 90.0, 78.0),
        (70.0, 120.0, 78.0),
        (80.0, 160.0, 117.0),
        (90.0, 200.0, 117.0),
        (100.0, 250.0, 156.0),
    ];
    let v = v.clamp(40.0, 100.0);
    let k = T.iter().position(|x| x.0 >= v).unwrap_or(6).max(1);
    let (a, b) = (T[k - 1], T[k]);
    let f = (v - a.0) / (b.0 - a.0);
    (a.1 + (b.1 - a.1) * f, if f < 0.5 { a.2 } else { b.2 })
}

/// Densifie une ligne (un point tous les [`PAS`] m au plus, z interpolée) ; abscisses.
fn densifier(l: &Ligne) -> (Vec<[f64; 3]>, Vec<f64>) {
    let mut out: Vec<[f64; 3]> = Vec::new();
    for w in l.windows(2) {
        let (a, b) = (w[0], w[1]);
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        let n = (d / PAS).ceil().max(1.0) as usize;
        for k in 0..n {
            let t = k as f64 / n as f64;
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]);
        }
    }
    out.extend(l.last());
    let mut s = vec![0.0; out.len()];
    for i in 1..out.len() {
        s[i] = s[i - 1] + (out[i][0] - out[i - 1][0]).hypot(out[i][1] - out[i - 1][1]);
    }
    (out, s)
}

/// Moyenne glissante du profil en long sur ± [`LISSAGE`] m.
fn lisser(s: &[f64], z: &[f64]) -> Vec<f64> {
    let n = z.len();
    let (mut a, mut b, mut somme) = (0usize, 0usize, 0.0f64);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        while b < n && s[b] <= s[i] + LISSAGE {
            somme += z[b];
            b += 1;
        }
        while s[a] < s[i] - LISSAGE {
            somme -= z[a];
            a += 1;
        }
        out.push(somme / (b - a) as f64);
    }
    out
}

/// Visibilité vers l'avant depuis chaque point (m, au plus `max`) : l'œil et l'objet à
/// [`OEIL`] au-dessus de l'axe ; masquée par un dos d'âne du profil en long, ou par un virage
/// dont la corde s'écarte de plus de `lateral` m de la route.
fn visibilite(pts: &[[f64; 3]], z: &[f64], s: &[f64], max: f64, lateral: f64) -> Vec<f64> {
    let n = pts.len();
    let mut v = vec![max; n];
    for i in 0..n {
        let (mut pente_max, mut bas, mut haut) = (f64::MIN, f64::MIN, f64::MAX);
        let mut dir0: Option<f64> = None;
        for j in i + 1..n {
            let ds = s[j] - s[i];
            if ds > max {
                break;
            }
            if ds <= 0.0 {
                continue;
            }
            let pente = (z[j] - z[i]) / ds;
            let (dx, dy) = (pts[j][0] - pts[i][0], pts[j][1] - pts[i][1]);
            let r = dx.hypot(dy).max(1e-3);
            let a = dy.atan2(dx);
            let a0 = *dir0.get_or_insert(a);
            let mut rel = a - a0;
            rel -= (rel / std::f64::consts::TAU).round() * std::f64::consts::TAU;
            if pente <= pente_max || rel < bas || rel > haut {
                v[i] = s[j - 1] - s[i];
                break;
            }
            pente_max = pente_max.max((z[j] - z[i] - OEIL) / ds);
            if r > lateral {
                let d = (lateral / r).asin();
                bas = bas.max(rel - d);
                haut = haut.min(rel + d);
            }
        }
    }
    v
}

/// Zones de la ligne axiale d'une route à double sens hors agglomération (IISR 7e partie,
/// art. 115 et 116) : continue où la visibilité, dans un sens ou l'autre, est inférieure à Δ ;
/// une zone de moins de [`ZONE_MIN`] est allongée, deux zones à moins de L réunies ; annonce
/// sur L avant et après.
fn zones_de(r: &Route) -> Vec<(f64, f64, u8)> {
    if r.ligne.iter().any(|p| p[2] <= INCONNUE) {
        return Vec::new();
    }
    let (pts, s) = densifier(&r.ligne);
    let n = pts.len();
    let total = s[n - 1];
    let z = lisser(&s, &pts.iter().map(|p| p[2]).collect::<Vec<_>>());
    let v15 = (f64::from(r.vitesse.max(50)) * 1.2 / 10.0).round() * 10.0;
    let (delta, annonce) = delta_et_annonce(v15);
    let lateral = largeur(r) / 2.0 + ACCOTEMENT + ECART_VUE;
    let avant = visibilite(&pts, &z, &s, delta, lateral);
    let rp: Vec<[f64; 3]> = pts.iter().rev().copied().collect();
    let rz: Vec<f64> = z.iter().rev().copied().collect();
    let rs: Vec<f64> = s.iter().rev().map(|x| total - x).collect();
    let mut arriere = visibilite(&rp, &rz, &rs, delta, lateral);
    arriere.reverse();
    // Zones continues, en intervalles d'abscisse, allongées à ZONE_MIN au moins ; deux zones
    // séparées de moins d'une annonce n'en font qu'une (sinon un bout d'annonce entre deux).
    let mut continues: Vec<(f64, f64)> = Vec::new();
    let mut i = 0;
    while i < n {
        if avant[i] >= delta && arriere[i] >= delta {
            i += 1;
            continue;
        }
        let j = (i..n).find(|&k| avant[k] >= delta && arriere[k] >= delta).unwrap_or(n);
        let (mut a, mut b) = (s[i], s[j - 1]);
        if b - a < ZONE_MIN {
            let m = (ZONE_MIN - (b - a)) / 2.0;
            (a, b) = (a - m, b + m);
        }
        let (a, b) = (a.max(0.0), b.min(total));
        match continues.last_mut() {
            Some(d) if a <= d.1 + annonce => d.1 = d.1.max(b),
            _ => continues.push((a, b)),
        }
        i = j;
    }
    // Annonces : sur L avant et après chaque zone continue, hors des zones continues.
    let mut zones: Vec<(f64, f64, u8)> = Vec::new();
    let mut fin = 0.0f64;
    for (k, &(a, b)) in continues.iter().enumerate() {
        let debut = (a - annonce).max(fin).max(0.0);
        if a > debut {
            zones.push((debut, a, ZONE_WARNING));
        }
        zones.push((a, b, ZONE_SOLID));
        let suivante = continues.get(k + 1).map_or(total, |x| x.0);
        let f = (b + annonce).min(suivante).min(total);
        if f > b {
            zones.push((b, f, ZONE_WARNING));
        }
        fin = f.max(b);
    }
    zones
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(ligne: Ligne, nature: u8, importance: u8, urbain: bool) -> Route {
        Route {
            id: 0,
            ligne,
            nature,
            importance,
            pos_sol: 0,
            largeur_dm: 60,
            voies: 2,
            sens: 0,
            acces_vl: 0,
            urbain,
            vitesse: 80,
            poids_dt: 0,
            hauteur_dm: 0,
            largeur_r_dm: 0,
            fictif: false,
            classement: 254,
            numero: String::new(),
            cyclable: [(254, 254); 2],
            bus: 254,
        }
    }

    #[test]
    fn carrefour_en_t_et_chaussees_separees() {
        // Une départementale (importance 2) traversée par une rue (importance 4), en ville.
        let rs = vec![
            route(vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0]], 2, 2, true),
            route(vec![[100.0, 0.0, 0.0], [200.0, 0.0, 0.0]], 2, 2, true),
            route(vec![[100.0, 0.0, 0.0], [100.0, 80.0, 0.0]], 2, 4, true),
        ];
        let m = marquer(&rs);
        assert_eq!(m.carrefours.len(), 1);
        let c = &m.carrefours[0];
        assert_eq!((c.id, c.drapeaux, c.niveau), ((1000u64 << 32), 0, 0));
        // La rue cède le passage, chaque branche a son passage piéton ; marge = 3 + 1,5 m.
        assert_eq!(m.routes[2].bouts[0].marques, MARK_GIVE_WAY | MARK_CROSSING);
        assert_eq!(m.routes[0].bouts[1].marques, MARK_CROSSING);
        assert!((m.routes[2].bouts[0].marge - 4.5).abs() < 1e-9);
        assert_eq!(m.routes[0].bouts[0], Bout::default(), "un bout sans carrefour");
        // Le contour enveloppe les trois coupes, à la largeur des chaussées.
        assert!(c.contour.iter().all(|p| p[1] >= -3.0 - 1e-9), "{:?}", c.contour);
        assert!(c.contour.len() >= 4);
        let xs: Vec<f64> = c.contour.iter().map(|p| p[0]).collect();
        assert!(xs.iter().copied().fold(f64::MAX, f64::min) <= 95.5 + 1e-9);

        // Deux chaussées séparées à 15 m, traversées par une route : un seul carrefour, le
        // tronçon entre les deux chaussées sans marquage ni marque.
        let rs = vec![
            route(vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0]], 1, 1, false),
            route(vec![[100.0, 0.0, 0.0], [200.0, 0.0, 0.0]], 1, 1, false),
            route(vec![[0.0, 15.0, 0.0], [100.0, 15.0, 0.0]], 1, 1, false),
            route(vec![[100.0, 15.0, 0.0], [200.0, 15.0, 0.0]], 1, 1, false),
            route(vec![[100.0, -80.0, 0.0], [100.0, 0.0, 0.0]], 2, 4, false),
            route(vec![[100.0, 0.0, 0.0], [100.0, 15.0, 0.0]], 2, 4, false),
            route(vec![[100.0, 15.0, 0.0], [100.0, 95.0, 0.0]], 2, 4, false),
        ];
        let m = marquer(&rs);
        assert_eq!((m.carrefours.len(), m.bilan.regroupes), (1, 1));
        assert_eq!(m.routes[5].bouts, [Bout { marge: 15.0, marques: 0 }; 2]);
        // Hors agglomération, face à une route de premier rang : STOP.
        assert_eq!(m.routes[4].bouts[1].marques, MARK_STOP);
        assert_eq!(m.routes[6].bouts[0].marques, MARK_STOP);
    }

    #[test]
    fn on_ne_cede_que_la_ou_l_on_arrive_et_ou_l_on_se_croise() {
        // Tronçons qui se rejoignent en (100, 0), leur sens : 1 celui de la ligne, 2 l'inverse.
        let vers = |de: [f64; 2], nature: u8, importance: u8, urbain: bool, sens: u8| Route {
            sens,
            ..route(vec![[de[0], de[1], 0.0], [100.0, 0.0, 0.0]], nature, importance, urbain)
        };
        let marques = |rs: &[Route]| -> (Vec<u8>, u8) {
            let m = marquer(rs);
            (m.routes.iter().map(|r| r.bouts[1].marques).collect(), m.carrefours[0].drapeaux)
        };
        let (ouest, est, sud, nord) = ([0.0, 0.0], [200.0, 0.0], [20.0, -60.0], [100.0, 90.0]);
        // Une sortie de voie express, en ville : une fourche, où rien ne se croise.
        let sortie = [vers(ouest, 0, 2, true, 1), vers(est, 0, 2, true, 2), vers(sud, 3, 2, true, 2)];
        assert_eq!(marques(&sortie), (vec![0, 0, 0], 0));
        // Une entrée : la bretelle cède, même hors agglomération et face à une route de premier rang.
        for urbain in [true, false] {
            let entree = [vers(ouest, 0, 2, urbain, 1), vers(est, 0, 2, urbain, 2), vers(sud, 3, 2, urbain, 1)];
            assert_eq!(marques(&entree), (vec![0, 0, MARK_GIVE_WAY], 0));
        }
        // La bretelle débouche sur une départementale moins importante qu'elle : elle cède encore.
        let debouche = [vers(ouest, 2, 4, false, 0), vers(est, 2, 4, false, 0), vers(sud, 3, 1, false, 1)];
        assert_eq!(marques(&debouche), (vec![0, 0, MARK_GIVE_WAY], 0));
        // Une rue à sens unique qui part d'une plus grande ne porte aucune ligne d'arrêt ; qui y arrive, si.
        let rue = |sens| [vers(ouest, 2, 4, true, 0), vers(est, 2, 4, true, 0), vers(nord, 2, 5, true, sens)];
        assert_eq!(marques(&rue(2)).0[2], MARK_CROSSING);
        assert_eq!(marques(&rue(1)).0[2], MARK_CROSSING | MARK_GIVE_WAY);
        // Un giratoire : on y cède toujours, sans STOP.
        let giratoire = [vers(ouest, 4, 1, false, 1), vers(est, 4, 1, false, 2), vers(nord, 2, 1, false, 0)];
        assert_eq!(marques(&giratoire), (vec![0, 0, MARK_GIVE_WAY], JUNCTION_ROUNDABOUT));
        // De grandes rues qui se croisent : des feux, sauf au bout de celle qu'on ne fait que prendre.
        let croisees = [vers(ouest, 2, 3, true, 0), vers(est, 2, 3, true, 0), vers(nord, 2, 3, true, 2)];
        let feux = MARK_SIGNALS | MARK_CROSSING;
        assert_eq!(marques(&croisees), (vec![feux, feux, MARK_CROSSING], JUNCTION_SIGNALS));
    }

    #[test]
    fn ligne_continue_derriere_un_dos_d_ane() {
        // 1 km en ligne droite, une bosse de 8 m au milieu : la visibilité y manque.
        let ligne: Ligne = (0..=100)
            .map(|k| {
                let x = f64::from(k) * 10.0;
                let z = 8.0 * (-((x - 500.0) / 60.0).powi(2)).exp();
                [x, 0.0, z]
            })
            .collect();
        let z = zones_de(&route(ligne, 2, 3, false));
        let solide: Vec<_> = z.iter().filter(|x| x.2 == ZONE_SOLID).collect();
        assert_eq!(solide.len(), 1, "{z:?}");
        assert!(solide[0].0 < 500.0 && solide[0].1 > 500.0);
        assert!(z.windows(2).all(|w| w[0].1 <= w[1].0), "triées et disjointes");
        assert!(z.iter().any(|x| x.2 == ZONE_WARNING && x.1 <= solide[0].0 + 1e-9));
        // Plat et droit : aucune zone.
        let plat: Ligne = vec![[0.0, 0.0, 10.0], [1000.0, 0.0, 10.0]];
        assert!(zones_de(&route(plat, 2, 3, false)).is_empty());
    }

    #[test]
    fn enveloppe_d_un_carre() {
        let h = enveloppe(vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.5, 0.5], [1.0, 0.0]]);
        assert_eq!(h, [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
    }
}
