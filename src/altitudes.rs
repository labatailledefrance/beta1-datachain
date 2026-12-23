//! Altitude inconnue ou fausse des tronçons (C-09, P-28) : la BD TOPO met −1000 m à certains
//! points, surtout sur les ouvrages ; un tablier tiré de ces points plongerait dans la mer.
//!
//! Là où une route passe **sous** un viaduc, elle donne aussi parfois au tablier l'altitude de la
//! route du dessous (pont de Brotonne : 58 m, 4 m puis 58 m en 16 m). Sur un ouvrage, un point
//! qui imposerait à la chaussée une pente impossible est donc faux : il est redressé d'abord,
//! par la droite entre ses voisins ([`redresser`]).
//!
//! La chaîne comble chaque point inconnu par la droite, le long du tronçon, entre les points
//! connus qui l'entourent. Un bout inconnu prend l'altitude d'un autre tronçon au même nœud
//! (la route au sol qui touche la culée), de proche en proche le long d'une suite de tronçons
//! inconnus ; un tronçon sur ouvrage encore inconnu prend aux bouts le relief du RGE ALTI (les
//! culées). Une route au sol sans aucune altitude connue reste telle quelle : le client la
//! pose sur le relief.

use std::collections::HashMap;

use crate::gpkg::Ligne;
use crate::objets::{Route, VoieFerree};

/// En deçà, une altitude de la BD TOPO est inconnue (elle vaut −1000).
pub const INCONNUE: f64 = -500.0;

/// Pente qu'aucune chaussée ni voie ferrée ne prend sur un ouvrage.
const PENTE_MAX: f64 = 0.15;
/// Écart d'altitude (m) en deçà duquel une forte pente entre deux points proches est du bruit.
const ECART_MIN: f64 = 1.0;
/// Natures de route redressées : les chaussées ; un chemin, un sentier ou un escalier peut être
/// raide.
const CHAUSSEES: std::ops::RangeInclusive<u8> = 0..=4;

/// Ce que [`combler`] a fait.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bilan {
    /// Points d'ouvrage d'altitude fausse, redressés.
    pub redresses: usize,
    /// Tronçons qui avaient au moins un point inconnu.
    pub troncons: usize,
    /// Points comblés.
    pub points: usize,
    /// Tronçons laissés sans aucune altitude connue.
    pub sans_altitude: usize,
    /// Dont des routes sur ouvrage (sans relief aux culées).
    pub ouvrages_sans_altitude: usize,
}

/// Clé d'un nœud : sa position au décimètre.
pub fn cle(p: [f64; 3]) -> (i64, i64) {
    ((p[0] * 10.0).round() as i64, (p[1] * 10.0).round() as i64)
}

fn connue(p: &[f64; 3]) -> bool {
    p[2] > INCONNUE
}

/// Tours de propagation d'un nœud à l'autre, au plus.
const TOURS: usize = 16;

/// Redresse les altitudes fausses des ouvrages et comble les altitudes inconnues des routes et
/// des voies ferrées ; `relief` donne l'altitude du sol en un point (m), pour les culées des
/// ouvrages qui restent inconnus.
pub fn combler(
    routes: &mut [Route],
    voies: &mut [VoieFerree],
    mut relief: impl FnMut(f64, f64) -> Option<f64>,
) -> Bilan {
    let inconnus = |l: &Ligne| l.iter().filter(|p| !connue(p)).count();
    let chaussees = routes.iter_mut().filter(|r| r.pos_sol >= 1 && CHAUSSEES.contains(&r.nature));
    let ferrees = voies.iter_mut().filter(|v| v.pos_sol >= 1);
    let mut ouvrages: Vec<(i8, &mut Ligne)> =
        chaussees.map(|r| (r.pos_sol, &mut r.ligne)).chain(ferrees.map(|v| (v.pos_sol, &mut v.ligne))).collect();
    let mut bilan = Bilan { redresses: redresser(&mut ouvrages), ..Bilan::default() };
    let avant: usize = routes.iter().map(|r| inconnus(&r.ligne)).chain(voies.iter().map(|v| inconnus(&v.ligne))).sum();
    bilan.troncons = routes.iter().filter(|r| inconnus(&r.ligne) > 0).count()
        + voies.iter().filter(|v| inconnus(&v.ligne) > 0).count();
    // De proche en proche : chaque tour connaît les bouts comblés au tour d'avant.
    let mut noeuds: HashMap<(i64, i64), f64> = HashMap::new();
    for _ in 0..TOURS {
        let n = noeuds.len();
        let lignes = routes.iter().map(|r| &r.ligne).chain(voies.iter().map(|v| &v.ligne));
        for l in lignes {
            for p in [l.first(), l.last()].into_iter().flatten().filter(|p| connue(p)) {
                noeuds.entry(cle(*p)).or_insert(p[2]);
            }
        }
        let lignes = routes.iter_mut().map(|r| &mut r.ligne).chain(voies.iter_mut().map(|v| &mut v.ligne));
        for l in lignes.filter(|l| !l.iter().all(connue)) {
            combler_ligne(l, &noeuds);
        }
        if noeuds.len() == n {
            break;
        }
    }
    // Ouvrages encore inconnus : le relief aux culées, puis la droite entre elles.
    let ouvrages = routes
        .iter_mut()
        .filter(|r| r.pos_sol >= 1)
        .map(|r| &mut r.ligne)
        .chain(voies.iter_mut().filter(|v| v.pos_sol >= 1).map(|v| &mut v.ligne));
    for l in ouvrages.filter(|l| !l.is_empty() && l.iter().all(|p| !connue(p))) {
        let n = l.len();
        for k in [0, n - 1] {
            if let Some(z) = relief(l[k][0], l[k][1]) {
                l[k][2] = z;
            }
        }
        combler_ligne(l, &HashMap::new());
    }
    let apres: usize = routes.iter().map(|r| inconnus(&r.ligne)).chain(voies.iter().map(|v| inconnus(&v.ligne))).sum();
    bilan.points = avant - apres;
    bilan.sans_altitude = routes.iter().filter(|r| !r.ligne.is_empty() && inconnus(&r.ligne) == r.ligne.len()).count()
        + voies.iter().filter(|v| !v.ligne.is_empty() && inconnus(&v.ligne) == v.ligne.len()).count();
    bilan.ouvrages_sans_altitude =
        routes.iter().filter(|r| r.pos_sol >= 1 && !r.ligne.is_empty() && inconnus(&r.ligne) == r.ligne.len()).count();
    bilan
}

/// Points d'altitude fausse d'un ouvrage. Deux points **se contredisent** si la pente de l'un à
/// l'autre est impossible ([`PENTE_MAX`]) ; le plus contredit est écarté, jusqu'à ce que les
/// autres s'accordent. À égalité, le plus bas : l'erreur vient de la route du dessous.
///
/// Analogie : des horloges qu'on compare deux à deux ; celle que le plus grand nombre contredit
/// est celle qui dérive.
fn aberrants(l: &Ligne, s: &[f64]) -> Vec<usize> {
    let contredit = |i: usize, j: usize| {
        let dz = (l[i][2] - l[j][2]).abs();
        dz > ECART_MIN && dz > PENTE_MAX * (s[i] - s[j]).abs()
    };
    let mut restants: Vec<usize> = (0..l.len()).filter(|&i| connue(&l[i])).collect();
    let mut faux = Vec::new();
    while let Some((k, n)) = restants
        .iter()
        .enumerate()
        .map(|(k, &i)| (k, restants.iter().filter(|&&j| contredit(i, j)).count()))
        .max_by(|a, b| a.1.cmp(&b.1).then(l[restants[b.0]][2].total_cmp(&l[restants[a.0]][2])))
        && n > 0
    {
        faux.push(restants.remove(k));
    }
    faux
}

/// Redresse les altitudes fausses ([`aberrants`]) des ouvrages (niveau au-dessus du sol, axe) : la
/// droite entre les points justes voisins. Un bout faux prend l'altitude des bouts justes du même
/// nœud et du même niveau, sinon la moyenne des bouts redressés : la chaussée reste continue d'un
/// tronçon au suivant. Rend le nombre de points redressés.
fn redresser(ouvrages: &mut [(i8, &mut Ligne)]) -> usize {
    let mut points = 0;
    // Bouts de chaque nœud et niveau, justes et redressés : somme des altitudes, nombre.
    let mut justes: HashMap<((i64, i64), i8), (f64, f64)> = HashMap::new();
    let mut refaits = justes.clone();
    let mut bouts_refaits: Vec<(usize, usize)> = Vec::new();
    for (o, (niveau, l)) in ouvrages.iter_mut().enumerate() {
        let s = abscisses(l);
        let faux = aberrants(l, &s);
        points += faux.len();
        let connus: Vec<usize> = (0..l.len()).filter(|i| connue(&l[*i]) && !faux.contains(i)).collect();
        for &i in &faux {
            if let Some(z) = entre_voisins(l, &s, &connus, i) {
                l[i][2] = z;
            }
        }
        for i in [0, l.len().saturating_sub(1)] {
            let Some(p) = l.get(i).filter(|p| connue(p)) else { continue };
            let refait = faux.contains(&i);
            if refait {
                bouts_refaits.push((o, i));
            }
            let bouts = if refait { &mut refaits } else { &mut justes };
            let e = bouts.entry((cle(*p), *niveau)).or_default();
            *e = (e.0 + p[2], e.1 + 1.0);
        }
    }
    for (o, i) in bouts_refaits {
        let (niveau, l) = &mut ouvrages[o];
        let k = (cle(l[i]), *niveau);
        if let Some(&(z, n)) = justes.get(&k).or_else(|| refaits.get(&k)) {
            l[i][2] = z / n;
        }
    }
    points
}

/// Abscisse curviligne de chaque point d'une ligne (m).
fn abscisses(l: &Ligne) -> Vec<f64> {
    let mut s = vec![0.0f64; l.len()];
    for i in 1..l.len() {
        s[i] = s[i - 1] + (l[i][0] - l[i - 1][0]).hypot(l[i][1] - l[i - 1][1]);
    }
    s
}

/// Altitude du point `i` par la droite entre les points `connus` (croissants) qui l'entourent, ou
/// celle du plus proche s'il n'y en a que d'un côté.
fn entre_voisins(l: &Ligne, s: &[f64], connus: &[usize], i: usize) -> Option<f64> {
    let k = connus.partition_point(|&c| c < i);
    match (k.checked_sub(1).map(|a| connus[a]), connus.get(k).copied()) {
        (Some(a), Some(b)) => {
            let t = if s[b] > s[a] { (s[i] - s[a]) / (s[b] - s[a]) } else { 0.0 };
            Some(l[a][2] + (l[b][2] - l[a][2]) * t)
        }
        (Some(a), None) => Some(l[a][2]),
        (None, Some(b)) => Some(l[b][2]),
        (None, None) => None,
    }
}

/// Comble une ligne : ses bouts depuis les nœuds, puis l'intérieur ([`entre_voisins`]).
fn combler_ligne(l: &mut Ligne, noeuds: &HashMap<(i64, i64), f64>) {
    let n = l.len();
    for k in [0, n.saturating_sub(1)] {
        if n > 0
            && !connue(&l[k])
            && let Some(&z) = noeuds.get(&cle(l[k]))
        {
            l[k][2] = z;
        }
    }
    let s = abscisses(l);
    let connus: Vec<usize> = (0..n).filter(|&i| connue(&l[i])).collect();
    for i in 0..n {
        if !connue(&l[i])
            && let Some(z) = entre_voisins(l, &s, &connus, i)
        {
            l[i][2] = z;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droite_entre_les_points_connus_et_les_culees() {
        let noeuds = HashMap::from([((0, 0), 10.0), ((3000, 0), 40.0)]);
        // Tablier entièrement inconnu : la droite entre les deux culées.
        let mut l = vec![[0.0, 0.0, -1000.0], [100.0, 0.0, -1000.0], [300.0, 0.0, -1000.0]];
        combler_ligne(&mut l, &noeuds);
        assert_eq!(l.iter().map(|p| p[2]).collect::<Vec<_>>(), [10.0, 20.0, 40.0]);
        // Un point inconnu au milieu de points connus.
        let mut l = vec![[5.0, 0.0, 12.0], [15.0, 0.0, -1000.0], [25.0, 0.0, 14.0]];
        combler_ligne(&mut l, &HashMap::new());
        assert!((l[1][2] - 13.0).abs() < 1e-9);
        // Rien de connu nulle part : laissé tel quel.
        let mut l = vec![[7.0, 7.0, -1000.0], [8.0, 7.0, -1000.0]];
        combler_ligne(&mut l, &noeuds);
        assert!(l.iter().all(|p| p[2] == -1000.0));
    }

    /// Ligne droite vers l'est depuis `x0`, de points (abscisse, altitude).
    fn profil(x0: f64, p: &[(f64, f64)]) -> Ligne {
        p.iter().map(|&(s, z)| [x0 + s, 0.0, z]).collect()
    }

    fn altitudes(l: &Ligne) -> Vec<f64> {
        l.iter().map(|p| (p[2] * 10.0).round() / 10.0).collect()
    }

    #[test]
    fn viaduc_sans_plongeon_vers_la_route_du_dessous() {
        // Profils de la BD TOPO : pont de Brotonne (un point), pont de l'Iroise (trois points, dont
        // un seul d'une pente impossible des deux côtés).
        let mut brotonne = profil(0.0, &[(113.0, 60.6), (160.0, 59.6), (176.0, 58.4), (184.0, 4.3), (192.0, 58.3)]);
        let mut iroise = profil(
            1000.0,
            &[(109.0, 31.2), (116.0, 31.8), (119.0, 32.0), (123.0, 32.3), (125.0, 28.0), (135.0, 17.0), (139.0, 17.6)],
        );
        iroise.extend(profil(1000.0, &[(242.0, 33.3), (406.0, 32.6)]));
        assert_eq!(redresser(&mut [(1, &mut brotonne), (1, &mut iroise)]), 4);
        assert_eq!(altitudes(&brotonne), [60.6, 59.6, 58.4, 58.4, 58.3]);
        assert_eq!(altitudes(&iroise), [31.2, 31.8, 32.0, 32.3, 32.3, 32.4, 32.4, 33.3, 32.6]);
    }

    #[test]
    fn bouts_redresses_continus_et_vraies_pentes_gardees() {
        // Deux tronçons du viaduc de Brotonne qui se touchent à l'aplomb de la route du dessous.
        let mut a = profil(0.0, &[(217.0, 55.2), (287.0, 58.9), (321.0, 11.2)]);
        let mut b = profil(321.0, &[(0.0, 11.2), (1.0, 14.5), (7.0, 59.3), (114.0, 61.2)]);
        // La route du dessous, au même nœud mais à un autre niveau : intacte et sans effet.
        let mut dessous = profil(321.0, &[(0.0, 11.2), (50.0, 11.0)]);
        assert_eq!(redresser(&mut [(2, &mut a), (2, &mut b), (1, &mut dessous)]), 3);
        assert_eq!(altitudes(&a), [55.2, 58.9, 59.1]);
        assert_eq!(altitudes(&b), [59.1, 59.3, 59.3, 61.2]);
        assert_eq!(altitudes(&dessous), [11.2, 11.0]);
        // Un bout juste au même nœud l'emporte.
        let mut c = profil(0.0, &[(200.0, 60.0), (300.0, 60.0), (321.0, 11.2)]);
        let mut d = profil(321.0, &[(0.0, 62.0), (100.0, 63.0)]);
        assert_eq!(redresser(&mut [(1, &mut c), (1, &mut d)]), 1);
        assert_eq!(altitudes(&c), [60.0, 60.0, 62.0]);
        // Une rampe raide, un petit ressaut, une altitude inconnue : rien à redresser.
        let mut rampe = profil(0.0, &[(0.0, 10.0), (100.0, 22.0), (102.0, 22.9), (150.0, -1000.0)]);
        let avant = rampe.clone();
        assert_eq!(redresser(&mut [(1, &mut rampe)]), 0);
        assert_eq!(rampe, avant);
    }
}
