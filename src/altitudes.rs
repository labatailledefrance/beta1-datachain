//! Altitude inconnue des tronçons (C-09, P-28) : la BD TOPO met −1000 m à certains points,
//! surtout sur les ouvrages ; un tablier tiré de ces points plongerait dans la mer.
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

/// Ce que [`combler`] a fait.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bilan {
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

/// Comble les altitudes inconnues des routes et des voies ferrées ; `relief` donne l'altitude
/// du sol en un point (m), pour les culées des ouvrages qui restent inconnus.
pub fn combler(
    routes: &mut [Route],
    voies: &mut [VoieFerree],
    mut relief: impl FnMut(f64, f64) -> Option<f64>,
) -> Bilan {
    let inconnus = |l: &Ligne| l.iter().filter(|p| !connue(p)).count();
    let mut bilan = Bilan::default();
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

/// Comble une ligne : ses bouts depuis les nœuds, puis l'intérieur par la droite entre les
/// points connus voisins (abscisse curviligne), ou le plus proche s'il n'y en a que d'un côté.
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
    let mut s = vec![0.0f64; n];
    for i in 1..n {
        s[i] = s[i - 1] + (l[i][0] - l[i - 1][0]).hypot(l[i][1] - l[i - 1][1]);
    }
    let connus: Vec<usize> = (0..n).filter(|&i| connue(&l[i])).collect();
    if connus.is_empty() {
        return;
    }
    for i in 0..n {
        if connue(&l[i]) {
            continue;
        }
        let k = connus.partition_point(|&c| c < i);
        let z = match (k.checked_sub(1).map(|a| connus[a]), connus.get(k).copied()) {
            (Some(a), Some(b)) => {
                let t = if s[b] > s[a] { (s[i] - s[a]) / (s[b] - s[a]) } else { 0.0 };
                l[a][2] + (l[b][2] - l[a][2]) * t
            }
            (Some(a), None) => l[a][2],
            (None, Some(b)) => l[b][2],
            (None, None) => continue,
        };
        l[i][2] = z;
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
}
