//! Lecture des messages GRIB2 de Météo-France (ARPEGE, AROME) : ce qu'il faut
//! pour la météo du jeu (A-11), pas tout le format.
//!
//! Un fichier GRIB2 est une suite de **messages** indépendants, un champ
//! chacun (un paramètre, un niveau, une échéance). Chaque message commence par
//! sa longueur : on peut lire les en-têtes un à un par plages HTTP, puis ne
//! télécharger que les messages voulus, comme on lirait la table des matières
//! d'un gros fichier avant de n'en copier que quelques chapitres.
//!
//! Pris en charge : grille en latitude et longitude régulière (gabarit 3.0),
//! produit instantané ou statistique sur un intervalle (4.0, 4.8), compression
//! CCSDS (5.42, [`crate::aec`]) ou simple (5.0), avec ou sans bitmap (le modèle de vagues n'a pas de valeur à terre).

use crate::aec;
use crate::erreur::{Erreur, Res};

/// Octets à lire au début d'un message pour en connaître l'en-tête (sections 0 à 4).
pub const ENTETE: usize = 512;

/// Identité d'un champ : discipline, catégorie, paramètre (tables WMO 4.1 et 4.2), type et valeur du niveau.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Parametre {
    pub discipline: u8,
    pub categorie: u8,
    pub numero: u8,
    pub niveau: u8,
    pub hauteur: u32,
}

/// En-tête d'un message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entete {
    /// Longueur du message entier (octets).
    pub longueur: u64,
    pub parametre: Parametre,
    /// Échéance (heures) ; pour un produit statistique (gabarit 8), début de l'intervalle.
    pub debut: u32,
    /// Fin de l'intervalle d'un produit statistique (heures) ; `debut` pour un instantané.
    pub fin: u32,
    /// Gabarit de la section 4 (0 : instantané, 8 : sur un intervalle).
    pub gabarit: u16,
}

/// Grille en latitude et longitude (micro-degrés), premier point et pas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrilleLatLon {
    pub ni: usize,
    pub nj: usize,
    pub la1: i64,
    pub lo1: i64,
    pub di: i64,
    pub dj: i64,
    /// Mode de balayage (table 3.4) : 0 = d'ouest en est, du nord au sud.
    pub balayage: u8,
}

impl GrilleLatLon {
    /// Valeur au point (latitude, longitude) en degrés, au plus proche ; `None` hors de la grille.
    pub fn indice(&self, lat: f64, lon: f64) -> Option<usize> {
        let (la1, lo1) = (self.la1 as f64 / 1e6, self.lo1 as f64 / 1e6);
        let (di, dj) = (self.di as f64 / 1e6, self.dj as f64 / 1e6);
        let sud_nord = self.balayage & 0x40 != 0;
        let j = if sud_nord { (lat - la1) / dj } else { (la1 - lat) / dj };
        let i = (lon - lo1).rem_euclid(360.0) / di;
        let (i, j) = (i.round(), j.round());
        // Grille globale : la dernière colonne rejoint la première.
        let i = if i as usize == self.ni && (self.ni as f64 * di - 360.0).abs() < 1e-6 { 0.0 } else { i };
        (i >= 0.0 && j >= 0.0 && (i as usize) < self.ni && (j as usize) < self.nj)
            .then(|| j as usize * self.ni + i as usize)
    }
}

/// Champ décodé ; un point sans valeur vaut NaN.
#[derive(Clone, Debug, PartialEq)]
pub struct Champ {
    pub entete: Entete,
    pub grille: GrilleLatLon,
    pub valeurs: Vec<f32>,
}

fn be<const N: usize>(b: &[u8], p: usize) -> Res<[u8; N]> {
    b.get(p..p + N).and_then(|s| s.try_into().ok()).ok_or_else(|| Erreur("GRIB : message tronqué".into()))
}
fn u16_(b: &[u8], p: usize) -> Res<u16> {
    Ok(u16::from_be_bytes(be(b, p)?))
}
fn u32_(b: &[u8], p: usize) -> Res<u32> {
    Ok(u32::from_be_bytes(be(b, p)?))
}
/// Entier signé en signe et valeur absolue (bit de poids fort = signe), sur 4 octets.
fn s32(b: &[u8], p: usize) -> Res<i64> {
    let v = u32_(b, p)?;
    let m = i64::from(v & 0x7FFF_FFFF);
    Ok(if v & 0x8000_0000 != 0 { -m } else { m })
}
fn s16(b: &[u8], p: usize) -> Res<i32> {
    let v = u16_(b, p)?;
    let m = i32::from(v & 0x7FFF);
    Ok(if v & 0x8000 != 0 { -m } else { m })
}

/// Sections du message `b` (à partir de la section 1) : (numéro, début, longueur).
fn sections(b: &[u8]) -> Res<Vec<(u8, usize, usize)>> {
    let mut v = Vec::new();
    let mut p = 16;
    while p + 4 <= b.len() {
        if &b[p..p + 4] == b"7777" {
            break;
        }
        let l = u32_(b, p)? as usize;
        let s = *b.get(p + 4).ok_or("GRIB : section tronquée")?;
        if l < 5 {
            return Err("GRIB : section de longueur invalide".into());
        }
        v.push((s, p, l));
        p += l;
    }
    Ok(v)
}

/// Longueur (octets) du message qui commence `b`, dont seize octets suffisent.
pub fn longueur(b: &[u8]) -> Res<u64> {
    if b.get(..4) != Some(b"GRIB") || b.get(7) != Some(&2) {
        return Err("GRIB : pas un message GRIB2".into());
    }
    Ok(u64::from_be_bytes(be(b, 8)?))
}

/// En-tête du message qui commence `b` (au moins jusqu'à la fin de la section 4,
/// [`ENTETE`] octets suffisent pour Météo-France).
pub fn entete(b: &[u8]) -> Res<Entete> {
    let longueur = longueur(b)?;
    let discipline = b[6];
    let mut p = 16;
    while p + 5 <= b.len() {
        let l = u32_(b, p)? as usize;
        if l < 5 {
            return Err("GRIB : section de longueur invalide".into());
        }
        if b[p + 4] == 4 {
            let s = &b[p..];
            let gabarit = u16_(s, 7)?;
            if gabarit != 0 && gabarit != 8 {
                return Err(Erreur(format!("GRIB : gabarit 4.{gabarit} non pris en charge")));
            }
            if s.get(17) != Some(&1) {
                return Err("GRIB : échéance hors heures".into());
            }
            let debut = u32_(s, 18)?;
            let fin = if gabarit == 8 {
                // Une seule plage statistique, en heures : début + durée.
                if s.get(41) != Some(&1) || s.get(48) != Some(&1) {
                    return Err("GRIB : intervalle statistique non pris en charge".into());
                }
                debut.checked_add(u32_(s, 49)?).ok_or("GRIB : intervalle trop long")?
            } else {
                debut
            };
            return Ok(Entete {
                longueur,
                parametre: Parametre {
                    discipline,
                    categorie: s[9],
                    numero: s[10],
                    niveau: s[22],
                    hauteur: u32_(s, 24)?,
                },
                debut,
                fin,
                gabarit,
            });
        }
        p += l;
    }
    Err("GRIB : section 4 introuvable dans l'en-tête".into())
}

/// Décode un message complet.
pub fn decoder(b: &[u8]) -> Res<Champ> {
    let entete = entete(b)?;
    if entete.longueur != b.len() as u64 || b.get(b.len().saturating_sub(4)..) != Some(b"7777") {
        return Err("GRIB : longueur du message incohérente".into());
    }
    let mut grille = None;
    let mut rep = None;
    let mut presents = None;
    let mut donnees = None;
    for (s, p, l) in sections(b)? {
        let x = b.get(p..p + l).ok_or("GRIB : section hors du message")?;
        match s {
            3 => {
                if u16_(x, 12)? != 0 {
                    return Err("GRIB : grille autre que latitude et longitude régulière".into());
                }
                grille = Some(GrilleLatLon {
                    ni: u32_(x, 30)? as usize,
                    nj: u32_(x, 34)? as usize,
                    la1: s32(x, 46)?,
                    lo1: s32(x, 50)?,
                    di: s32(x, 63)?,
                    dj: s32(x, 67)?,
                    balayage: *x.get(71).ok_or("GRIB : section 3 tronquée")?,
                });
            }
            5 => rep = Some(x),
            6 => match x.get(5) {
                Some(255) => {}
                Some(0) => presents = Some(&x[6..]),
                _ => return Err("GRIB : bitmap non prise en charge".into()),
            },
            7 => donnees = Some(&x[5..]),
            _ => {}
        }
    }
    let grille = grille.ok_or("GRIB : pas de section 3")?;
    let rep = rep.ok_or("GRIB : pas de section 5")?;
    let donnees = donnees.ok_or("GRIB : pas de section 7")?;
    let n = u32_(rep, 5)? as usize;
    let attendus = match presents {
        None => grille.ni * grille.nj,
        Some(b) => (0..grille.ni * grille.nj).filter(|&k| bit(b, k)).count(),
    };
    if n != attendus {
        return Err("GRIB : nombre de points différent de la grille".into());
    }
    let gabarit = u16_(rep, 9)?;
    let r = f32::from_be_bytes(be(rep, 11)?);
    let e = s16(rep, 15)?;
    let d = s16(rep, 17)?;
    let bits = u32::from(*rep.get(19).ok_or("GRIB : section 5 tronquée")?);
    let entiers = if bits == 0 {
        vec![0; n]
    } else {
        match gabarit {
            0 => {
                let mut v = Vec::with_capacity(n);
                let mut p = 0usize;
                for _ in 0..n {
                    let mut x = 0u32;
                    for _ in 0..bits {
                        let o = *donnees.get(p / 8).ok_or("GRIB : données tronquées")?;
                        x = x << 1 | u32::from(o >> (7 - p % 8) & 1);
                        p += 1;
                    }
                    v.push(x);
                }
                v
            }
            42 => {
                let drapeaux = *rep.get(21).ok_or("GRIB : section 5 tronquée")?;
                let j = usize::from(*rep.get(22).ok_or("GRIB : section 5 tronquée")?);
                let rsi = usize::from(u16_(rep, 23)?);
                aec::decoder(donnees, n, bits, j, rsi, drapeaux)?
            }
            g => return Err(Erreur(format!("GRIB : gabarit 5.{g} non pris en charge"))),
        }
    };
    let (deux_e, dix_d) = (2f64.powi(e), 10f64.powi(d));
    let mut lues = entiers.into_iter().map(|x| ((f64::from(r) + f64::from(x) * deux_e) / dix_d) as f32);
    let valeurs = match presents {
        None => lues.collect(),
        Some(b) => (0..grille.ni * grille.nj)
            .map(|k| if bit(b, k) { lues.next().unwrap_or(f32::NAN) } else { f32::NAN })
            .collect(),
    };
    Ok(Champ { entete, grille, valeurs })
}

/// Le point `k` d'une bitmap a-t-il une valeur ?
fn bit(b: &[u8], k: usize) -> bool {
    b.get(k / 8).is_some_and(|o| o >> (7 - k % 8) & 1 == 1)
}

/// Messages d'essai, pour les lecteurs de fichiers.
#[cfg(test)]
pub(crate) mod essai {
    use super::Parametre;

    /// Message d'essai du paramètre `p` à l'échéance `heure` : grille 3 × 2 grossière, compression simple sur 8 bits ;
    /// `presents` : la bitmap des points qui ont une valeur, s'il en faut une.
    pub fn message(p: Parametre, heure: u32, valeurs: &[u8], presents: Option<u8>) -> Vec<u8> {
        let mut s1 = vec![0u8; 21];
        s1[..4].copy_from_slice(&21u32.to_be_bytes());
        s1[4] = 1;
        let mut s3 = vec![0u8; 72];
        s3[..4].copy_from_slice(&72u32.to_be_bytes());
        s3[4] = 3;
        s3[30..34].copy_from_slice(&3u32.to_be_bytes());
        s3[34..38].copy_from_slice(&2u32.to_be_bytes());
        s3[46..50].copy_from_slice(&50_000_000u32.to_be_bytes());
        s3[50..54].copy_from_slice(&(0x8000_0000u32 | 2_000_000).to_be_bytes());
        s3[63..67].copy_from_slice(&1_000_000u32.to_be_bytes());
        s3[67..71].copy_from_slice(&500_000u32.to_be_bytes());
        let mut s4 = vec![0u8; 34];
        s4[..4].copy_from_slice(&34u32.to_be_bytes());
        s4[4] = 4;
        (s4[9], s4[10]) = (p.categorie, p.numero);
        s4[17] = 1;
        s4[18..22].copy_from_slice(&heure.to_be_bytes());
        s4[22] = p.niveau;
        s4[24..28].copy_from_slice(&p.hauteur.to_be_bytes());
        let mut s5 = vec![0u8; 21];
        s5[..4].copy_from_slice(&21u32.to_be_bytes());
        s5[4] = 5;
        s5[5..9].copy_from_slice(&(valeurs.len() as u32).to_be_bytes());
        s5[11..15].copy_from_slice(&(-10.0f32).to_be_bytes());
        s5[15..17].copy_from_slice(&0x8001u16.to_be_bytes()); // E = −1 : pas de 0,5
        s5[19] = 8;
        let s6 = presents.map_or(vec![0, 0, 0, 6, 6, 255], |b| vec![0, 0, 0, 7, 6, 0, b]);
        let mut s7 = vec![0, 0, 0, 0, 7];
        s7.extend_from_slice(valeurs);
        let l7 = s7.len() as u32;
        s7[..4].copy_from_slice(&l7.to_be_bytes());
        let corps: Vec<u8> = [s1, s3, s4, s5, s6, s7].concat();
        let total = 16 + corps.len() as u64 + 4;
        let mut m = [b'G', b'R', b'I', b'B', 0, 0, p.discipline, 2].to_vec();
        m.extend_from_slice(&total.to_be_bytes());
        m.extend(corps);
        m.extend_from_slice(b"7777");
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vent à 10 m, vers l'est.
    const VENT: Parametre = Parametre { discipline: 0, categorie: 2, numero: 2, niveau: 103, hauteur: 10 };

    fn message(valeurs: &[u8]) -> Vec<u8> {
        essai::message(VENT, 7, valeurs, None)
    }

    #[test]
    fn message_simple() {
        let m = message(&[0, 1, 2, 20, 40, 60]);
        let e = entete(&m[..m.len().min(ENTETE)]).unwrap();
        assert_eq!(e.parametre, VENT);
        assert_eq!((e.debut, e.fin, e.gabarit, e.longueur), (7, 7, 0, m.len() as u64));
        let c = decoder(&m).unwrap();
        assert_eq!(c.valeurs, vec![-10.0, -9.5, -9.0, 0.0, 10.0, 20.0]);
        assert_eq!((c.grille.la1, c.grille.lo1), (50_000_000, -2_000_000));
        // Ligne 2 (au sud, 49,5°), colonne 2 (0°).
        assert_eq!(c.grille.indice(49.5, 0.0), Some(5));
        assert_eq!(c.grille.indice(40.0, 0.0), None);
    }

    #[test]
    fn des_points_sans_valeur() {
        // Le deuxième et le cinquième points sont à terre.
        let c = decoder(&essai::message(VENT, 7, &[0, 1, 2, 20], Some(0b1011_0100))).unwrap();
        let v: Vec<Option<f32>> = c.valeurs.iter().map(|v| (!v.is_nan()).then_some(*v)).collect();
        assert_eq!(v, [Some(-10.0), None, Some(-9.5), Some(-9.0), None, Some(0.0)]);
        // Plus de valeurs que de points présents : refusé.
        assert!(decoder(&essai::message(VENT, 7, &[0, 1, 2, 20, 40], Some(0b1011_0100))).is_err());
    }

    #[test]
    fn messages_abimes() {
        let m = message(&[0, 1, 2, 20, 40, 60]);
        assert!(decoder(&m[..m.len() - 1]).is_err());
        let mut x = m.clone();
        x[7] = 1;
        assert!(entete(&x).is_err());
        assert!(entete(b"GRIB").is_err());
        assert!(decoder(&message(&[0, 1, 2])).is_err());
    }
}
