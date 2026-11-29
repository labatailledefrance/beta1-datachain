//! Masque des terres du monde (`monde.bin`, format de `beta1_common::monde`) :
//! les polygones de Natural Earth 10 m (`ne_10m_land.shp`, domaine public,
//! B-06) rastérisés en équirectangulaire, pour le globe du client (C-03).
//!
//! Un pixel est en terre si son centre est dans un polygone (règle pair-impair
//! par enregistrement : les trous des anneaux intérieurs sont respectés).

use std::path::Path;

use beta1_common::monde::Monde;

use crate::erreur::{Contexte, Res};

/// Largeur du masque : 8 192 × 4 096 pixels, 4,9 km à l'équateur (comme P-26).
pub const LARGEUR: usize = 8192;

/// Anneaux (lon, lat) de chaque polygone d'un shapefile de type 5 (Polygon).
pub fn lire_shp(b: &[u8]) -> Res<Vec<Vec<Vec<[f64; 2]>>>> {
    let be = |k: usize| -> Res<u32> {
        Ok(u32::from_be_bytes(b.get(k..k + 4).ctx("shapefile tronqué")?.try_into().ctx("shapefile")?))
    };
    let le32 = |k: usize| -> Res<u32> {
        Ok(u32::from_le_bytes(b.get(k..k + 4).ctx("shapefile tronqué")?.try_into().ctx("shapefile")?))
    };
    let lef = |k: usize| -> Res<f64> {
        Ok(f64::from_le_bytes(b.get(k..k + 8).ctx("shapefile tronqué")?.try_into().ctx("shapefile")?))
    };
    if be(0)? != 9994 || le32(32)? != 5 {
        return Err("shapefile : signature ou type (polygone attendu) inattendu".into());
    }
    let fin = (be(24)? as usize * 2).min(b.len());
    let mut k = 100;
    let mut polygones = Vec::new();
    while k + 8 <= fin {
        let long = be(k + 4)? as usize * 2;
        let r = k + 8;
        k = r + long;
        if k > fin {
            return Err("shapefile : enregistrement tronqué".into());
        }
        match le32(r)? {
            0 => continue,
            5 => {}
            t => return Err(format!("shapefile : forme {t} inattendue").into()),
        }
        let (nparts, npts) = (le32(r + 36)? as usize, le32(r + 40)? as usize);
        let parts = r + 44;
        let pts = parts + 4 * nparts;
        if pts + 16 * npts > k {
            return Err("shapefile : polygone tronqué".into());
        }
        let debuts: Vec<usize> = (0..nparts).map(|p| le32(parts + 4 * p).map(|v| v as usize)).collect::<Res<_>>()?;
        let mut anneaux = Vec::with_capacity(nparts);
        for (p, &d) in debuts.iter().enumerate() {
            let f = debuts.get(p + 1).copied().unwrap_or(npts);
            if d > f || f > npts {
                return Err("shapefile : parties dans le désordre".into());
            }
            anneaux.push((d..f).map(|i| Ok([lef(pts + 16 * i)?, lef(pts + 16 * i + 8)?])).collect::<Res<Vec<_>>>()?);
        }
        polygones.push(anneaux);
    }
    Ok(polygones)
}

/// Rastérise les polygones sur un masque de `largeur` pixels.
pub fn rasteriser(polygones: &[Vec<Vec<[f64; 2]>>], largeur: usize) -> Res<Monde> {
    let mut m = Monde::vide(largeur).ctx("largeur du masque")?;
    let (w, h) = (m.largeur(), m.hauteur());
    let pas = 360.0 / w as f64;
    for anneaux in polygones {
        // Lignes (centres de pixels) touchées par le polygone.
        let (mut lmin, mut lmax) = (f64::MAX, f64::MIN);
        for a in anneaux {
            for p in a {
                lmin = lmin.min(p[1]);
                lmax = lmax.max(p[1]);
            }
        }
        if lmin > lmax {
            continue;
        }
        let y0 = ((90.0 - lmax) / pas - 0.5).ceil().max(0.0) as usize;
        let y1 = (((90.0 - lmin) / pas - 0.5).floor().min(h as f64 - 1.0)).max(-1.0) as isize;
        if y1 < y0 as isize {
            continue;
        }
        let mut coupes: Vec<Vec<f64>> = vec![Vec::new(); y1 as usize + 1 - y0];
        for a in anneaux {
            for (i, p) in a.iter().enumerate() {
                let q = a[(i + 1) % a.len()];
                let (ya, yb) = ((90.0 - p[1]) / pas - 0.5, (90.0 - q[1]) / pas - 0.5);
                if ya == yb {
                    continue;
                }
                // Lignes y telles que min ≤ y < max (demi-ouvert : un sommet n'est compté qu'une fois).
                let (lo, hi) = if ya < yb { (ya, yb) } else { (yb, ya) };
                let mut y = lo.ceil().max(y0 as f64);
                while y < hi && y <= y1 as f64 {
                    let t = (y - ya) / (yb - ya);
                    let lon = p[0] + t * (q[0] - p[0]);
                    coupes[y as usize - y0].push((lon + 180.0) / pas - 0.5);
                    y += 1.0;
                }
            }
        }
        for (dy, c) in coupes.iter_mut().enumerate() {
            c.sort_by(f64::total_cmp);
            for paire in c.as_chunks::<2>().0 {
                let xa = paire[0].ceil().max(0.0) as usize;
                let xb = paire[1].floor().min(w as f64 - 1.0);
                if xb < 0.0 {
                    continue;
                }
                for x in xa..=xb as usize {
                    m.poser(x, y0 + dy, true);
                }
            }
        }
    }
    Ok(m)
}

/// `ne_10m_land.shp` → `sortie` (relu avant d'être renommé) ; rend l'empreinte (16 caractères hexadécimaux).
pub fn executer(source: &Path, sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let b = std::fs::read(source).ctx(source.display())?;
    let polygones = lire_shp(&b)?;
    let m = rasteriser(&polygones, LARGEUR)?;
    let f = m.encode(|c| crate::zst(c, 19).unwrap_or_default());
    if Monde::decode(&f).ok().as_ref() != Some(&m) {
        return Err("monde : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &f).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let terre = m.octets().iter().filter(|&&o| o != 0).count();
    println!(
        "monde : {} polygones, {}×{} pixels, {:.1} % de terre, {:.2} Mo, {:.1} s",
        polygones.len(),
        m.largeur(),
        m.hauteur(),
        100.0 * terre as f64 / (m.largeur() * m.hauteur()) as f64,
        f.len() as f64 / 1e6,
        t0.elapsed().as_secs_f64()
    );
    Ok(blake3::hash(&f).to_hex()[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use beta1_common::geodesie::Geo;

    #[test]
    fn carre_troue() {
        // Carré de 40° avec un trou de 20° au centre.
        let ext = vec![[-20.0, -20.0], [-20.0, 20.0], [20.0, 20.0], [20.0, -20.0]];
        let trou = vec![[-10.0, -10.0], [10.0, -10.0], [10.0, 10.0], [-10.0, 10.0]];
        let m = rasteriser(&[vec![ext, trou]], 64).unwrap_or_else(|e| panic!("{e}"));
        assert!(m.terre(Geo { lat: 15.0, lon: 15.0 }));
        assert!(!m.terre(Geo { lat: 0.0, lon: 0.0 }));
        assert!(!m.terre(Geo { lat: 30.0, lon: 0.0 }));
        // Pixels de 5,625° : 8 centres sur 40°, 4 sur 20° ; 64 - 16.
        assert_eq!(m.octets().iter().filter(|&&o| o != 0).count(), 48);
    }

    #[test]
    fn shapefile_minimal() {
        // En-tête de 100 octets + un polygone triangulaire.
        let mut b = vec![0u8; 100];
        b[..4].copy_from_slice(&9994u32.to_be_bytes());
        b[32..36].copy_from_slice(&5u32.to_le_bytes());
        let mut r = Vec::new();
        r.extend_from_slice(&5u32.to_le_bytes());
        r.extend_from_slice(&[0; 32]);
        r.extend_from_slice(&1u32.to_le_bytes());
        r.extend_from_slice(&4u32.to_le_bytes());
        r.extend_from_slice(&0u32.to_le_bytes());
        for p in [[0.0f64, 0.0], [10.0, 0.0], [0.0, 10.0], [0.0, 0.0]] {
            r.extend_from_slice(&p[0].to_le_bytes());
            r.extend_from_slice(&p[1].to_le_bytes());
        }
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&((r.len() / 2) as u32).to_be_bytes());
        b.extend_from_slice(&r);
        let l = (b.len() / 2) as u32;
        b[24..28].copy_from_slice(&l.to_be_bytes());
        let p = lire_shp(&b).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.len(), 1);
        assert_eq!(p[0][0].len(), 4);
        assert!(lire_shp(&b[..120]).is_err());
    }
}
