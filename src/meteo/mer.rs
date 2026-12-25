//! État de la mer (A-11) : hauteur significative des vagues, du modèle **MFWAM** de Météo-France, publiée en données
//! ouvertes au même endroit qu'ARPEGE (`vague-surcote`).
//!
//! La métropole a son modèle au 1/40 de degré, assez fin pour que l'abri d'une baie s'y voie : la mer peut être forte au
//! large et praticable à Camaret. L'outre-mer prend le modèle mondial, au 1/10. Une échéance toutes les trois heures : la
//! houle change lentement.
//!
//! Le modèle n'a pas de valeur à terre, ni dans une rade fermée comme celle de Brest : le jeu y tient l'eau pour abritée
//! ([`beta1_common::meteo::Mer`]).

use beta1_common::meteo::{Grille, Mer, PAS_DE_MER};
use ureq::Agent;

use crate::erreur::{Contexte, Res};
use crate::grib::{Champ, Parametre};

use super::paquets::{self, Message, Recu};
use super::{BASE, HEURE_MS, SIX_HEURES, iso, prelever};

/// Hauteur significative des vagues et de la houle (table WMO 4.2, discipline 10), en m.
const HAUTEUR: Parametre = Parametre { discipline: 10, categorie: 0, numero: 3, niveau: 101, hauteur: 0 };
/// Heures entre deux échéances gardées.
const PAS: u32 = 3;
/// Runs essayés, du plus récent au plus ancien : deux jours.
const RUNS: i64 = 8;

/// Un modèle publié : le dossier de sa grille, sa dernière échéance (heures), les mers qu'on y prend. Un fichier par
/// échéance ; la première est à une heure.
struct Modele {
    dossier: &'static str,
    derniere: u32,
    grilles: &'static [Grille],
}

/// Métropole et Corse au 1/40 de degré ; Antilles, Guyane, La Réunion, Mayotte, Saint-Pierre-et-Miquelon au 1/10.
const MODELES: [Modele; 2] = [
    Modele {
        dossier: "0025",
        derniere: 51,
        grilles: &[Grille { sud: 41_000, ouest: -6_000, pas: 25, lignes: 421, colonnes: 641 }],
    },
    Modele {
        dossier: "01",
        derniere: 102,
        grilles: &[
            Grille { sud: 14_200, ouest: -63_300, pas: 100, lignes: 42, colonnes: 27 },
            Grille { sud: 2_000, ouest: -54_800, pas: 100, lignes: 42, colonnes: 34 },
            Grille { sud: -22_000, ouest: 54_700, pas: 100, lignes: 17, colonnes: 17 },
            Grille { sud: -13_500, ouest: 44_500, pas: 100, lignes: 14, colonnes: 14 },
            Grille { sud: 46_200, ouest: -57_000, pas: 100, lignes: 14, colonnes: 16 },
        ],
    },
];

fn url(run: i64, dossier: &str, heure: u32) -> String {
    let r = iso(run);
    format!("{BASE}/{r}/vague-surcote/MFWAM/{dossier}/SP1/vague-surcote-MFWAM__{dossier}__SP1__{heure:03}H__{r}.grib2")
}

/// Heure du run de vagues à prendre pour chaque échéance d'une prévision de `heures` h qui commence `retard` h après
/// lui : la plus proche que le modèle publie.
fn echeances(retard: u32, heures: u32, derniere: u32) -> Vec<u32> {
    (0..=heures.div_ceil(PAS)).map(|k| (retard + k * PAS).clamp(1, derniere)).collect()
}

/// Dernier run de vagues publié au complet, `run` ou plus ancien.
fn dernier_run(agent: &Agent, run: i64) -> Res<Option<i64>> {
    for k in 0..RUNS {
        let r = run - k * SIX_HEURES;
        let mut complet = true;
        for m in &MODELES {
            complet = complet && paquets::taille(agent, &url(r, m.dossier, m.derniere))?.is_some();
        }
        if complet {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// Hauteurs (1/10 m) d'une mer, d'après celles de ses points à chacune de ses échéances (m ; NaN : pas de mer).
fn mer(grille: Grille, echeances: &[&[f32]]) -> Res<Mer> {
    let mut mer = Mer::new(grille, PAS * HEURE_MS as u32, echeances.len()).ctx("grille de mer")?;
    let hauteurs = echeances.iter().flat_map(|v| v.iter());
    for (h, v) in mer.hauteurs.iter_mut().zip(hauteurs) {
        if v.is_finite() {
            *h = (v * 10.0).round().clamp(0.0, f32::from(PAS_DE_MER - 1)) as u8;
        }
    }
    Ok(mer)
}

/// Mers d'une prévision d'ARPEGE qui commence à `run` et dure `heures` h ; vide si aucun run de vagues n'est publié.
pub(super) fn mers(agent: &Agent, run: i64, heures: u32, connexions: usize) -> Res<Vec<Mer>> {
    let Some(vagues) = dernier_run(agent, run)? else { return Ok(Vec::new()) };
    let retard = ((run - vagues) / HEURE_MS) as u32;
    println!("vagues : run {}", iso(vagues));
    let mut mers = Vec::new();
    for m in &MODELES {
        let voulues = echeances(retard, heures, m.derniere);
        let mut fichiers = voulues.clone();
        fichiers.dedup();
        // Un message par fichier : on ne lit que les en-têtes qui le précèdent, et ceux qui le suivent.
        let messages: Vec<Vec<Message<()>>> = paquets::en_parallele(&fichiers, connexions, |&h| {
            paquets::index(agent, &url(vagues, m.dossier, h), 1, &[((), HAUTEUR)], [h, h])
        })?;
        let points = |_: &Message<()>, c: &Champ| prelever(c, m.grilles);
        let recus: Vec<Recu<()>> = paquets::recevoir(agent, &messages.concat(), connexions, points)?;
        let champs = voulues
            .iter()
            .map(|&h| recus.iter().find(|r| r.a == h).ctx(format!("vagues {} à {h} h : absentes", m.dossier)))
            .collect::<Res<Vec<_>>>()?;
        let mut debut = 0;
        for &g in m.grilles {
            let points = debut..debut + g.points();
            debut = points.end;
            let suite = champs
                .iter()
                .map(|r| r.valeurs.get(points.clone()).ctx("vagues : points manquants"))
                .collect::<Res<Vec<&[f32]>>>()?;
            mers.push(mer(g, &suite)?);
        }
    }
    Ok(mers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_des_vagues() {
        assert_eq!(
            url(1_796_018_400_000, "0025", 3),
            "https://meteofrance-pnt.s3.rbx.io.cloud.ovh.net/pnt/2026-11-30T06:00:00Z/vague-surcote/MFWAM/0025/SP1/vague-surcote-MFWAM__0025__SP1__003H__2026-11-30T06:00:00Z.grib2"
        );
    }

    #[test]
    fn echeances_publiees() {
        // Même run : la première heure publiée tient lieu de l'heure zéro.
        assert_eq!(echeances(0, 9, 51), [1, 3, 6, 9]);
        // Un run plus ancien commence plus loin, et s'arrête à sa dernière échéance.
        assert_eq!(echeances(6, 48, 51)[..3], [6, 9, 12]);
        assert_eq!(echeances(6, 48, 51).last(), Some(&51));
        assert_eq!(echeances(6, 48, 102).last(), Some(&54));
        assert_eq!(echeances(0, 1, 51), [1, 3]);
    }

    #[test]
    fn mers_dans_le_format() {
        for g in MODELES.iter().flat_map(|m| m.grilles) {
            assert!(Mer::new(*g, PAS * HEURE_MS as u32, 17).is_some(), "{g:?}");
        }
        // Chaque mer entoure ses côtes : Brest et Bastia, Fort-de-France, Cayenne, Saint-Denis, Mamoudzou, Saint-Pierre.
        let villes =
            [(48.39, -4.49), (14.6, -61.07), (4.93, -52.33), (-20.88, 55.45), (-12.78, 45.23), (46.78, -56.17)];
        for (g, (lat, lon)) in MODELES.iter().flat_map(|m| m.grilles).zip(villes) {
            let coins = [g.geo(1, 1), g.geo(usize::from(g.lignes) - 2, usize::from(g.colonnes) - 2)];
            assert!(lat > coins[0].lat && lat < coins[1].lat && lon > coins[0].lon && lon < coins[1].lon, "{g:?}");
        }
        assert!(MODELES[0].grilles[0].geo(0, 640).lon >= 9.99, "la Corse aussi");
    }

    #[test]
    fn hauteurs_et_terre() {
        let g = Grille { sud: 0, ouest: 0, pas: 100, lignes: 2, colonnes: 2 };
        let m = mer(g, &[&[0.04, 1.26, f32::NAN, 99.0], &[f32::NAN, 0.0, 14.2, 2.0]]).unwrap();
        assert_eq!(m.hauteurs, [0, 13, PAS_DE_MER, 254, PAS_DE_MER, 0, 142, 20]);
    }
}
