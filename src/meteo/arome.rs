//! Météo fine de la métropole (A-11) : modèle **AROME** de Météo-France au 1/40 de degré, publié en données ouvertes au
//! même endroit qu'ARPEGE.
//!
//! AROME voit ce qu'ARPEGE lisse : l'averse d'une vallée, le brouillard d'une rade, la brise d'une côte. Il ne couvre que
//! la métropole et ses abords : l'outre-mer, et le vent en altitude, qui change peu d'un lieu à l'autre, restent ceux
//! d'ARPEGE.
//!
//! La grille du jeu a une maille au dixième de degré, bien plus large que celle du modèle : chaque point y prend la moyenne
//! de ce qui l'entoure. Une averse y compte pour la place qu'elle occupe, qu'elle tombe ou non sur le point.

use beta1_common::geodesie::Geo;
use beta1_common::meteo::{Grille, Mesure, Prevision};

use crate::erreur::{Contexte, Erreur, Res};
use crate::grib::Champ;

use super::paquets::Recu;
use super::{A_HAUTEUR, AU_SOL, Champs, GRILLES, HEURE_MS, Modele, PAR_ETAGE, Quoi};

/// Le modèle : un fichier toutes les six heures, des quarante-huit premières heures.
pub(super) const AROME: Modele = Modele {
    nom: "arome",
    maille: "0025",
    fichiers: &[
        ("00H06H", 0, 6),
        ("07H12H", 7, 12),
        ("13H18H", 13, 18),
        ("19H24H", 19, 24),
        ("25H30H", 25, 30),
        ("31H36H", 31, 36),
        ("37H42H", 37, 42),
        ("43H48H", 43, 48),
    ],
    paquets: &[AU_SOL, PAR_ETAGE, A_HAUTEUR],
};

/// Grille de la métropole et de la Corse au dixième de degré : elle contient celle d'ARPEGE, qu'elle remplace.
pub(super) const METROPOLE: Grille = Grille { sud: 41_000, ouest: -5_800, pas: 100, lignes: 106, colonnes: 159 };

/// Valeurs des points de `g`, chacune la moyenne des points du champ à moins d'une demi-maille ; NaN s'il n'y en a pas.
pub(super) fn moyennes(c: &Champ, g: &Grille) -> Res<Vec<f32>> {
    let (de, dn) = (c.grille.di as f64 / 1e6, c.grille.dj as f64 / 1e6);
    let demi = |pas: f64| (f64::from(g.pas) / 2000.0 / pas + 1e-6).floor() as i32;
    let (colonnes, lignes) = (demi(de), demi(dn));
    let mut v = Vec::with_capacity(g.points());
    for l in 0..usize::from(g.lignes) {
        for k in 0..usize::from(g.colonnes) {
            let p = g.geo(l, k);
            let (mut somme, mut n) = (0.0f32, 0.0f32);
            for y in -lignes..=lignes {
                for x in -colonnes..=colonnes {
                    let (lat, lon) = (p.lat + f64::from(y) * dn, p.lon + f64::from(x) * de);
                    let Some(i) = c.grille.indice(lat, lon) else {
                        return Err(Erreur(format!("point {lat:.2} {lon:.2} hors du champ")));
                    };
                    if c.valeurs[i].is_finite() {
                        (somme, n) = (somme + c.valeurs[i], n + 1.0);
                    }
                }
            }
            v.push(somme / n);
        }
    }
    Ok(v)
}

/// La prévision `large` d'ARPEGE, dont la métropole passe à la maille d'AROME, d'après ses champs `recus` au même run :
/// le temps au sol et les nuages sont les siens, le vent en altitude reste celui d'ARPEGE.
pub(super) fn affiner(large: &Prevision, recus: Vec<Recu<Quoi>>) -> Res<Prevision> {
    let mut grilles = GRILLES.to_vec();
    grilles[0] = METROPOLE;
    let mut p = Prevision::new(large.run, large.pas, large.echeances, grilles).ctx("grilles")?;
    let champs = Champs::new(recus, METROPOLE.points())?;
    let colonnes = usize::from(METROPOLE.colonnes);
    let bords = &GRILLES[0];
    let (sud_ouest, nord_est) =
        (bords.geo(0, 0), bords.geo(usize::from(bords.lignes) - 1, usize::from(bords.colonnes) - 1));
    for e in 0..large.echeances {
        for (k, m) in champs.temps(e as u32)?.into_iter().enumerate() {
            // Au bord, la grille d'ARPEGE s'arrête un peu avant celle-ci : son dernier point.
            let ici = METROPOLE.geo(k / colonnes, k % colonnes);
            let ici = Geo {
                lat: ici.lat.clamp(sud_ouest.lat, nord_est.lat),
                lon: ici.lon.clamp(sud_ouest.lon, nord_est.lon),
            };
            let arpege =
                large.au_point(ici, large.run + e as i64 * HEURE_MS).ctx("point hors de la grille d'ARPEGE")?;
            let vents = Mesure::de(&arpege).vents;
            let i = p.indice(e, 0, k);
            p.valeurs[i] = Mesure { vents, ..m }.quantifier();
        }
        for (g, n) in GRILLES.iter().map(Grille::points).enumerate().skip(1) {
            let (de, vers) = (large.indice(e, g, 0), p.indice(e, g, 0));
            p.valeurs[vers..vers + n].copy_from_slice(&large.valeurs[de..de + n]);
        }
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{d_arpege, recus};
    use super::*;
    use crate::grib::{Entete, GrilleLatLon, Parametre};

    /// Un champ au 1/40 de degré, du nord au sud comme AROME : chaque point y vaut `valeur(latitude, longitude)`.
    fn champ([sud, nord]: [i64; 2], [ouest, est]: [i64; 2], valeur: impl Fn(f64, f64) -> f32) -> Champ {
        const PAS: i64 = 25_000;
        let (ni, nj) = (((est - ouest) * 1_000_000 / PAS) as usize + 1, ((nord - sud) * 1_000_000 / PAS) as usize + 1);
        let grille =
            GrilleLatLon { ni, nj, la1: nord * 1_000_000, lo1: ouest * 1_000_000, di: PAS, dj: PAS, balayage: 0 };
        let parametre = Parametre { discipline: 0, categorie: 0, numero: 0, niveau: 103, hauteur: 2 };
        let entete = Entete { longueur: 0, parametre, debut: 0, fin: 0, gabarit: 0 };
        let point = |k: usize| valeur(nord as f64 - (k / ni) as f64 * 0.025, ouest as f64 + (k % ni) as f64 * 0.025);
        Champ { entete, grille, valeurs: (0..ni * nj).map(point).collect() }
    }

    #[test]
    fn chaque_point_prend_la_moyenne_de_sa_maille() {
        let g = Grille { sud: 47_000, ouest: -5_000, pas: 100, lignes: 11, colonnes: 21 };
        // Un champ qui varie régulièrement : sa moyenne autour d'un point est sa valeur au point.
        let v = moyennes(&champ([46, 49], [-6, -2], |lat, lon| (lat * 10.0 + lon) as f32), &g).unwrap();
        assert_eq!(v.len(), g.points());
        for (l, k) in [(0, 0), (4, 7), (10, 20)] {
            let p = g.geo(l, k);
            let attendu = (p.lat * 10.0 + p.lon) as f32;
            assert!((v[l * 21 + k] - attendu).abs() < 1e-2, "{} pour {attendu}", v[l * 21 + k]);
        }
        // Une averse d'un seul point du modèle, à côté du point de la grille : un vingt-cinquième de sa pluie.
        let averse = |lat: f64, lon: f64| if (lat - 47.525).hypot(lon + 4.0) < 0.01 { 50.0 } else { 0.0 };
        let v = moyennes(&champ([46, 49], [-6, -2], averse), &g).unwrap();
        assert!((v[5 * 21 + 10] - 2.0).abs() < 1e-3 && v.iter().sum::<f32>() < 2.1);
        // Un point sans valeur ne compte pas ; hors du champ, une erreur.
        let v = moyennes(&champ([46, 49], [-6, -2], |lat, _| if lat > 47.51 { f32::NAN } else { 3.0 }), &g).unwrap();
        assert!(v[5 * 21] == 3.0 && v[7 * 21].is_nan());
        assert!(moyennes(&champ([47, 49], [-6, -2], |_, _| 0.0), &g).is_err());
    }

    #[test]
    fn la_metropole_a_la_maille_d_arome() {
        let arpege = |q: Quoi, e: u32| match q {
            Quoi::Temperature => 280.15,
            Quoi::VentEtage(k, i) => f32::from(k) * 10.0 + f32::from(i),
            Quoi::Precipitations | Quoi::Neige => 0.0,
            _ => (e as f32).min(1.0),
        };
        let large = super::super::assembler(HEURE_MS, 4, d_arpege(3, arpege)).unwrap();
        let arome = |q: Quoi, e: u32| match q {
            Quoi::Temperature => 285.15,
            Quoi::Precipitations => 8.0 * e as f32,
            Quoi::Neige => 0.0,
            Quoi::Nuages | Quoi::Etage(_) => 0.5,
            _ => 0.0,
        };
        // AROME ne donne la nébulosité qu'à partir de la première heure.
        let mut champs = recus(&AROME, METROPOLE.points(), 3, arome);
        champs.retain(|r| r.a > 0 || !matches!(r.quoi, Quoi::Nuages | Quoi::Etage(_)));
        let p = affiner(&large, champs).unwrap();
        assert_eq!((p.run, p.echeances, p.grilles[0]), (HEURE_MS, 4, METROPOLE));
        let brest = Geo { lat: 48.39, lon: -4.49 };
        for h in 0..4 {
            let m = p.au_point(brest, p.run + h * HEURE_MS).unwrap();
            assert_eq!((m.temperature, m.pluie_mmh(), m.nuages, m.etages), (12, 8.0, 50, [50; 3]), "{h} h");
            assert_eq!(m.vents, [[0, 1], [10, 11], [20, 21]], "le vent en altitude reste celui d'ARPEGE");
        }
        // Tout le bord de la métropole a son vent ; l'outre-mer n'a pas changé.
        for g in [METROPOLE.geo(0, 0), METROPOLE.geo(104, 0), METROPOLE.geo(50, 0), METROPOLE.geo(60, 157)] {
            assert_eq!(p.au_point(g, p.run).unwrap().vents[2], [20, 21], "{g:?}");
        }
        let fort_de_france = Geo { lat: 14.6, lon: -61.07 };
        let ici = p.run + 2 * HEURE_MS;
        assert_eq!(p.au_point(fort_de_france, ici), large.au_point(fort_de_france, ici));
        assert_eq!(p.au_point(fort_de_france, ici).unwrap().temperature, 7);
    }

    #[test]
    fn la_grille_contient_celle_d_arpege() {
        let coin = |g: &Grille| g.geo(usize::from(g.lignes) - 1, usize::from(g.colonnes) - 1);
        let (a, b) = (GRILLES[0], METROPOLE);
        assert!(b.sud <= a.sud && b.ouest <= a.ouest);
        assert!(coin(&b).lat >= coin(&a).lat - 1e-9 && coin(&b).lon >= coin(&a).lon - 1e-9);
    }
}
