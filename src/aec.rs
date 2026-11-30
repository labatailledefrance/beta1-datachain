//! Décodeur CCSDS 121.0-B (*Adaptive Entropy Coding*, AEC), celui de libaec,
//! pour les champs GRIB2 du gabarit 5.42 (ARPEGE et AROME de Météo-France).
//!
//! Le flux est une suite de **blocs** de `j` échantillons ; un en-tête (ID)
//! dit comment chaque bloc est codé : bloc nul (suite de blocs à zéro),
//! seconde extension (paires de petites valeurs), *split-sample* (`k` bits de
//! poids faible en clair, le reste en code unaire) ou non compressé. Avec le
//! prétraitement, chaque **intervalle de référence** (`rsi` blocs) commence par
//! un échantillon en clair, et les suivants sont des écarts au précédent
//! repliés en entiers positifs (0, −1, +1, −2…). Comme un `gzip` spécialisé
//! pour des mesures qui varient peu d'un point au voisin.
//!
//! Écrit ici plutôt que pris dans une crate : une centaine de lignes, sans
//! dépendance, et il ne lit que des fichiers de Météo-France.

use crate::erreur::{Erreur, Res};

/// Échantillons signés (non utilisé par Météo-France : refusé).
pub const SIGNE: u8 = 1;
/// Échantillons de 17 à 24 bits rangés sur 3 octets (sans effet ici : on rend des `u32`).
pub const TROIS_OCTETS: u8 = 2;
/// Octets de poids fort d'abord (sans effet ici).
pub const POIDS_FORT: u8 = 4;
/// Prétraitement : écarts au précédent, repliés.
pub const PRETRAITEMENT: u8 = 8;
/// Codes restreints pour 1 à 4 bits.
pub const RESTREINT: u8 = 16;
/// Chaque intervalle de référence commence sur un octet.
pub const RSI_ALIGNE: u8 = 32;

/// Lecteur de bits, poids fort d'abord.
struct Bits<'a> {
    b: &'a [u8],
    /// Position, en bits.
    p: usize,
}

impl Bits<'_> {
    fn lire(&mut self, n: u32) -> Res<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let o = *self.b.get(self.p / 8).ok_or("AEC : flux tronqué")?;
            v = v << 1 | u32::from(o >> (7 - self.p % 8) & 1);
            self.p += 1;
        }
        Ok(v)
    }
    /// Code unaire (*fundamental sequence*) : nombre de zéros avant un un.
    fn unaire(&mut self) -> Res<u32> {
        let mut n = 0u32;
        loop {
            let o = *self.b.get(self.p / 8).ok_or("AEC : flux tronqué")?;
            let bit = o >> (7 - self.p % 8) & 1;
            self.p += 1;
            if bit == 1 {
                return Ok(n);
            }
            n += 1;
            if n > 1 << 16 {
                return Err("AEC : code unaire trop long".into());
            }
        }
    }
    fn aligner(&mut self) {
        self.p = self.p.div_ceil(8) * 8;
    }
}

/// Table de la seconde extension : pour le code `m`, (somme des deux valeurs, premier code de cette somme).
fn table_se() -> Vec<(u32, u32)> {
    let mut t = Vec::with_capacity(91);
    let mut k = 0;
    for i in 0..13 {
        let ms = k;
        for _ in 0..=i {
            t.push((i, ms));
            k += 1;
        }
    }
    t
}

/// Décode `n` échantillons de `bits` bits (1 à 32), blocs de `j` (8, 16, 32 ou
/// 64), intervalles de `rsi` blocs, options `drapeaux`.
pub fn decoder(donnees: &[u8], n: usize, bits: u32, j: usize, rsi: usize, drapeaux: u8) -> Res<Vec<u32>> {
    if !(1..=32).contains(&bits) || ![8, 16, 32, 64].contains(&j) || rsi == 0 || rsi > 4096 {
        return Err(Erreur(format!("AEC : paramètres refusés ({bits} bits, blocs de {j}, rsi {rsi})")));
    }
    if drapeaux & (SIGNE | RESTREINT) != 0 {
        return Err(Erreur(format!("AEC : options {drapeaux:#x} non prises en charge")));
    }
    let pp = drapeaux & PRETRAITEMENT != 0;
    let id_len = if bits > 16 {
        5
    } else if bits > 8 {
        4
    } else {
        3
    };
    let id_max = (1u32 << id_len) - 1;
    let se = table_se();
    let xmax: u32 = if bits == 32 { u32::MAX } else { (1 << bits) - 1 };
    let mut r = Bits { b: donnees, p: 0 };
    let mut sortie: Vec<u32> = Vec::with_capacity(n);
    let par_rsi = rsi * j;
    while sortie.len() < n {
        // Un intervalle de référence : échantillons bruts (écarts repliés), puis post-traitement.
        let debut = sortie.len();
        let mut brut: Vec<u32> = Vec::with_capacity(par_rsi);
        while brut.len() < par_rsi && debut + brut.len() < n {
            let reference = pp && brut.is_empty();
            let id = r.lire(id_len)?;
            if id == 0 {
                let seconde = r.lire(1)? == 1;
                if reference {
                    brut.push(r.lire(bits)?);
                }
                if seconde {
                    let mut i = usize::from(reference);
                    while i < j {
                        let m = r.unaire()? as usize;
                        let &(somme, ms) = se.get(m).ok_or("AEC : seconde extension hors table")?;
                        let d1 = m as u32 - ms;
                        if i % 2 == 0 {
                            brut.push(somme - d1);
                            i += 1;
                        }
                        brut.push(d1);
                        i += 1;
                    }
                } else {
                    // Blocs nuls : 1 à 4, puis « reste du segment » (5), puis 5 à 63.
                    let mut blocs = r.unaire()? as usize + 1;
                    if blocs == 5 {
                        let b = brut.len() / j;
                        blocs = (rsi - b).min(64 - b % 64);
                    } else if blocs > 5 {
                        blocs -= 1;
                    }
                    let zeros = blocs * j - usize::from(reference);
                    brut.extend(std::iter::repeat_n(0, zeros));
                }
            } else if id == id_max {
                for _ in 0..j {
                    brut.push(r.lire(bits)?);
                }
            } else {
                let k = id - 1;
                if reference {
                    brut.push(r.lire(bits)?);
                }
                let m = j - usize::from(reference);
                let mut fs = Vec::with_capacity(m);
                for _ in 0..m {
                    fs.push(r.unaire()?);
                }
                for f in fs {
                    let v = f.checked_shl(k).ok_or("AEC : décalage trop grand")? | r.lire(k)?;
                    brut.push(v);
                }
            }
        }
        if drapeaux & RSI_ALIGNE != 0 {
            r.aligner();
        }
        brut.truncate(n - debut);
        if !pp {
            sortie.extend(brut);
            continue;
        }
        // Post-traitement : la référence, puis chaque écart replié appliqué au précédent.
        let mut it = brut.into_iter();
        let Some(mut x) = it.next() else { break };
        sortie.push(x);
        let med = xmax / 2 + 1;
        for d in it {
            let demi = (d >> 1) + (d & 1);
            let masque = if x & med != 0 { xmax } else { 0 };
            if demi <= masque ^ x {
                x = x.wrapping_add((d >> 1) ^ !((d & 1).wrapping_sub(1)));
            } else {
                x = masque ^ d;
            }
            sortie.push(x);
        }
    }
    sortie.truncate(n);
    Ok(sortie)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Écrivain de bits, poids fort d'abord (encodeur d'essai).
    #[derive(Default)]
    struct Ecrit {
        b: Vec<u8>,
        n: usize,
    }

    impl Ecrit {
        fn bits(&mut self, v: u32, n: u32) {
            for i in (0..n).rev() {
                if self.n.is_multiple_of(8) {
                    self.b.push(0);
                }
                if v >> i & 1 == 1 {
                    let k = self.b.len() - 1;
                    self.b[k] |= 1 << (7 - self.n % 8);
                }
                self.n += 1;
            }
        }
        fn unaire(&mut self, v: u32) {
            for _ in 0..v {
                self.bits(0, 1);
            }
            self.bits(1, 1);
        }
    }

    /// Repli d'un écart (encodeur de référence de la norme, non signé).
    fn replier(x: u32, prec: u32, xmax: u32) -> u32 {
        let (x, prec) = (i64::from(x), i64::from(prec));
        let d = x - prec;
        let theta = prec.min(i64::from(xmax) - prec);
        let v = if 0 <= d && d <= theta {
            2 * d
        } else if -theta <= d && d < 0 {
            -2 * d - 1
        } else {
            theta + d.abs()
        };
        v as u32
    }

    #[test]
    fn split_sample_avec_pretraitement() {
        // 12 bits, blocs de 8, 2 blocs par intervalle : deux intervalles, le dernier incomplet.
        let (bits, j, rsi) = (12u32, 8usize, 2usize);
        let xmax = (1 << bits) - 1;
        let valeurs: Vec<u32> = (0..27)
            .map(|i| (2000 + (i * 37 % 11) * 3 - (i % 4) * 7 + if i == 9 { 2000 } else { 0 }) as u32 & xmax)
            .collect();
        let mut w = Ecrit::default();
        for intervalle in valeurs.chunks(j * rsi) {
            let mut prec = intervalle[0];
            let mut residus = Vec::new();
            for &x in &intervalle[1..] {
                residus.push(replier(x, prec, xmax));
                prec = x;
            }
            for (b, bloc) in intervalle.chunks(j).enumerate() {
                let k = 3u32;
                w.bits(k + 1, 4);
                let res: Vec<u32> = if b == 0 {
                    w.bits(intervalle[0], bits);
                    residus[..bloc.len() - 1].to_vec()
                } else {
                    residus[b * j - 1..b * j - 1 + bloc.len()].to_vec()
                };
                // Bloc incomplet à la fin : complété de zéros, comme libaec.
                let mut res = res;
                res.resize(if b == 0 { j - 1 } else { j }, 0);
                for &v in &res {
                    w.unaire(v >> k);
                }
                for &v in &res {
                    w.bits(v & ((1 << k) - 1), k);
                }
            }
        }
        let d = decoder(&w.b, valeurs.len(), bits, j, rsi, PRETRAITEMENT | POIDS_FORT).unwrap();
        assert_eq!(d, valeurs);
    }

    #[test]
    fn blocs_nuls_seconde_extension_et_non_compresse() {
        let (bits, j, rsi) = (8u32, 8usize, 4usize);
        let mut w = Ecrit::default();
        // Bloc 1 : nul avec référence 100 (ID 0, bit 0, référence, 1 bloc → code 0).
        w.bits(0, 3);
        w.bits(0, 1);
        w.bits(100, 8);
        w.unaire(0);
        // Bloc 2 : seconde extension, paires (0, 2) puis (1, 0) puis (0, 0) × 2 : +1, −1 repliés en 2 et 1.
        w.bits(0, 3);
        w.bits(1, 1);
        let se = table_se();
        let paires = [(0u32, 2u32), (1, 0), (0, 0), (0, 0)];
        for (a, b) in paires {
            let s = a + b;
            let ms = se.iter().position(|&(x, _)| x == s).unwrap() as u32;
            w.unaire(ms + b);
        }
        // Bloc 3 : non compressé.
        w.bits(7, 3);
        for v in [0u32, 2, 4, 6, 8, 10, 12, 14] {
            w.bits(v, 8);
        }
        // Bloc 4 : nuls jusqu'à la fin de l'intervalle (code 4 → « reste du segment »).
        w.bits(0, 3);
        w.bits(0, 1);
        w.unaire(4);
        let d = decoder(&w.b, 32, bits, j, rsi, PRETRAITEMENT).unwrap();
        let mut attendu = vec![100u32; 8];
        // Écarts repliés 0, 2 (+1), 1 (−1), 0…
        attendu.extend([100, 101, 100, 100, 100, 100, 100, 100]);
        // Non compressé : écarts repliés 0, 2, 4… = +0, +1, +2…
        let mut x = 100;
        for v in [0u32, 2, 4, 6, 8, 10, 12, 14] {
            x += v / 2;
            attendu.push(x);
        }
        attendu.extend(std::iter::repeat_n(x, 8));
        assert_eq!(d, attendu);
    }

    #[test]
    fn entrees_hostiles() {
        assert!(decoder(&[], 10, 12, 32, 128, PRETRAITEMENT).is_err());
        assert!(decoder(&[0xFF; 4], 1000, 12, 32, 128, PRETRAITEMENT).is_err());
        assert!(decoder(&[0; 16], 10, 0, 32, 128, 0).is_err());
        assert!(decoder(&[0; 16], 10, 12, 7, 128, 0).is_err());
        assert!(decoder(&[0; 16], 10, 12, 32, 128, SIGNE).is_err());
        // Que des zéros : code unaire sans fin, refusé sans boucler.
        assert!(decoder(&[0; 64], 10, 12, 32, 128, PRETRAITEMENT).is_err());
    }
}
