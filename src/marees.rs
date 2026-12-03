//! Marées (`marees.bin`, format de `beta1_common::marees`) : les constantes
//! harmoniques de **FES2022** (amplitude et retard de phase de 34 ondes, grille
//! mondiale au 1/30 de degré) au centre de chaque tile côtière de la
//! publication (terre et mer dans `index.bin`), pour le serveur (estran
//! couvert ou découvert, G-02) et le client (annuaire des marées, A-11).
//!
//! FES2022 se télécharge avec un compte AVISO+ : les fichiers sont fournis à la
//! main dans les sources, tels que servis par AVISO+ (`<onde>_fes2022.nc.xz`,
//! version « extrapolée », qui prolonge l'océan sur la terre proche), vérifiés
//! par le manifeste, jamais servis ni versionnés ; seules les constantes
//! interpolées sortent. Attribution : FES2022 (CNES, LEGOS, NOVELTIS, CLS),
//! distribué par AVISO+.
//!
//! - Un fichier `.nc.xz` est décompressé en mémoire (un fichier `.nc` est lu tel
//!   quel) ; quatre ondes à la fois. Le masque (`mask_fes2022*`) est ignoré.
//! - Seules les lignes de chaque territoire sont lues (toute la longueur des
//!   lignes : la métropole est de part et d'autre du méridien d'origine).
//! - Interpolation bilinéaire en complexe (A·cos G, A·sin G) : une phase de 359°
//!   et une de 1° donnent 0°, pas 180°. Un point sans valeur (terre au-delà de
//!   l'extrapolation) prend la moyenne de ses voisins valides, sinon le point
//!   valide le plus proche à 5 mailles au plus ; au-delà, la tile est laissée
//!   sans marée et comptée dans le journal.
//! - Plus haute et plus basse mer : prédiction sur 19 ans (2026 à 2044), toutes
//!   les 10 min. Le cycle nodal de 18,6 ans fait varier l'amplitude des ondes
//!   de quelques pour cent (M2 : ±4 %) : une enveloppe sur un cycle entier est
//!   une borne valable quelle que soit la date de la partie (plus hautes et plus
//!   basses mers astronomiques du SHOM).
//! - Niveau moyen : 0 (IGN69 confondu avec le niveau moyen local) ; l'écart
//!   réel, quelques décimètres selon la côte, est **à vérifier** (références
//!   altimétriques maritimes du SHOM, Licence Ouverte).
//!
//! Comparées aux prédictions du SHOM (Ouessant, Le Conquet, Roscoff, Cherbourg,
//! Granville), les pleines et basses mers tombent à moins de 10 min, les
//! hauteurs à quelques pour cent. La rade de Brest, pourtant dans le maillage de
//! FES2022 (son masque), y est fausse : marée 23 min trop tôt. Au fond de la
//! baie du Mont-Saint-Michel, le marnage atteint 16,5 m (enveloppe sur 19 ans),
//! vraisemblance **à vérifier**. Les tiles loin de toute donnée native
//! (estuaires) prennent les valeurs de l'embouchure ; le masque n'est pas lu.

use std::path::{Path, PathBuf};

use beta1_common::geo::{Pos, TileId};
use beta1_common::geodesie::{Geo, geo_de};
use beta1_common::index::NationalIndex;
use beta1_common::marees::{Arguments, Constantes, Marees, ONDES, onde_par_nom};
use netcdf_reader::{NcFile, NcSliceInfo, NcSliceInfoElem};
use rayon::prelude::*;

use crate::erreur::{Contexte, Res};

/// Ondes sans lesquelles la marée n'a pas de sens.
pub const ESSENTIELLES: [&str; 8] = ["M2", "S2", "N2", "K2", "K1", "O1", "P1", "Q1"];

/// Marge autour des tiles d'un territoire (degrés).
const MARGE: f64 = 0.5;
/// Recherche du point valide le plus proche (mailles).
const RAYON: i64 = 5;
/// Ondes lues à la fois (chacune décompressée en mémoire : quelques centaines de Mo).
const LOT: usize = 4;
/// Cycle de la plus haute et de la plus basse mer : 19 ans, du 1er janvier 2026
/// au 1er janvier 2045 (ms UTC), plus que le cycle nodal de 18,6 ans.
const CYCLE: (i64, i64) = (1_767_225_600_000, 2_366_841_600_000);
/// Pas de la prédiction (ms).
const PAS: i64 = 600_000;
/// Tranche de calcul : 365 jours de pas (f·cos et f·sin des 34 ondes : 29 Mo).
const TRANCHE: i64 = 365 * 86_400_000;

/// Fichiers d'ondes (`<onde>_fes2022*.nc` ou `.nc.xz`) donnés, ou trouvés dans
/// les dossiers donnés (toute profondeur), triés par onde ; le masque est
/// ignoré ; deux fichiers pour une même onde sont une erreur.
pub fn fichiers(chemins: &[PathBuf]) -> Res<Vec<(usize, PathBuf)>> {
    let mut out: Vec<(usize, PathBuf)> = Vec::new();
    let mut vus: Vec<PathBuf> = Vec::new();
    let mut pile = chemins.to_vec();
    while let Some(d) = pile.pop() {
        if !d.is_dir() {
            vus.push(d);
            continue;
        }
        for e in std::fs::read_dir(&d).ctx(d.display())? {
            pile.push(e.ctx(d.display())?.path());
        }
    }
    for p in vus {
        let nom = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let Some(base) = nom.strip_suffix(".nc").or_else(|| nom.strip_suffix(".nc.xz")) else { continue };
        if base.starts_with("mask") {
            continue;
        }
        let Some((onde, _)) = base.split_once("_fes2022") else { continue };
        let k = onde_par_nom(onde).ctx(format!("{} : onde « {onde} » inconnue", p.display()))?;
        if let Some((_, autre)) = out.iter().find(|(o, _)| *o == k) {
            return Err(format!("onde {} en double : {} et {}", ONDES[k].nom, autre.display(), p.display()).into());
        }
        out.push((k, p));
    }
    out.sort();
    for e in ESSENTIELLES {
        let k = onde_par_nom(e).ctx(e)?;
        if !out.iter().any(|(o, _)| *o == k) {
            return Err(format!("FES2022 : onde {e} absente").into());
        }
    }
    Ok(out)
}

/// Fenêtre d'une grille mondiale : lignes `l0..l1` de toutes les colonnes.
struct Fenetre {
    /// Latitude de la ligne 0 de la grille et pas (degrés).
    lat0: f64,
    dlat: f64,
    /// Longitude de la colonne 0 et pas (degrés).
    lon0: f64,
    dlon: f64,
    colonnes: usize,
    l0: usize,
    lignes: usize,
    /// Partie réelle et imaginaire (mm), NaN hors de l'océan.
    re: Vec<f64>,
    im: Vec<f64>,
}

/// Axe régulier d'une variable de coordonnées : (premier, pas, longueur).
fn axe(f: &NcFile, noms: &[&str]) -> Res<(f64, f64, usize)> {
    let nom = noms.iter().find(|n| f.variable(n).is_ok()).ctx(format!("aucune variable parmi {noms:?}"))?;
    let v = f.read_variable_as_f64(nom).ctx(nom)?;
    let v: Vec<f64> = v.iter().copied().collect();
    if v.len() < 2 {
        return Err(format!("{nom} : moins de deux valeurs").into());
    }
    let pas = (v[v.len() - 1] - v[0]) / (v.len() - 1) as f64;
    if pas <= 0.0 || v.windows(2).any(|w| ((w[1] - w[0]) - pas).abs() > pas * 1e-3) {
        return Err(format!("{nom} : axe irrégulier ou décroissant").into());
    }
    Ok((v[0], pas, v.len()))
}

/// Facteur vers le millimètre d'après l'attribut `units`.
fn vers_mm(f: &NcFile, var: &str) -> Res<f64> {
    let v = f.variable(var).ctx(var)?;
    let u = v.attribute("units").and_then(|a| a.value.as_string()).unwrap_or_default();
    match u.trim().to_lowercase().as_str() {
        "cm" | "centimeters" | "centimetres" => Ok(10.0),
        "m" | "meters" | "metres" => Ok(1000.0),
        "mm" | "millimeters" | "millimetres" => Ok(1.0),
        autre => Err(format!("{var} : unité « {autre} » inattendue").into()),
    }
}

/// Ouvre un fichier d'onde, décompressé en mémoire s'il est en xz.
fn ouvrir(chemin: &Path) -> Res<NcFile> {
    let ctx = chemin.display();
    let xz = chemin.extension().is_some_and(|e| e.eq_ignore_ascii_case("xz"));
    if !xz {
        return NcFile::open(chemin).ctx(&ctx);
    }
    let f = std::fs::File::open(chemin).ctx(&ctx)?;
    let mut r = lzma_rust2::XzReader::new(std::io::BufReader::new(f), true);
    let mut v = Vec::new();
    std::io::Read::read_to_end(&mut r, &mut v).ctx(format!("{ctx} : xz"))?;
    NcFile::from_vec(v).ctx(&ctx)
}

/// Fenêtres d'un fichier d'onde, une par bande `(zone, sud, nord)` (marge comprise).
fn fenetres(chemin: &Path, bandes: &[(u8, f64, f64)]) -> Res<Vec<(u8, Fenetre)>> {
    let f = ouvrir(chemin)?;
    bandes.iter().map(|&(z, s, n)| Ok((z, lire(&f, chemin, s - MARGE, n + MARGE)?))).collect()
}

/// Lit les lignes couvrant `[sud, nord]` d'un fichier d'onde ouvert.
fn lire(f: &NcFile, chemin: &Path, sud: f64, nord: f64) -> Res<Fenetre> {
    let ctx = chemin.display();
    let (lat0, dlat, nlat) = axe(f, &["lat", "latitude"]).ctx(&ctx)?;
    let (lon0, dlon, colonnes) = axe(f, &["lon", "longitude"]).ctx(&ctx)?;
    let nom = |debut: &str| -> Res<String> {
        let vs = f.variables().ctx(&ctx)?;
        Ok(vs
            .iter()
            .find(|v| v.name().to_lowercase().starts_with(debut))
            .ctx(format!("{ctx} : pas de {debut}*"))?
            .name()
            .to_owned())
    };
    let (amp, pha) = (nom("amp")?, nom("pha")?);
    let mm = vers_mm(f, &amp).ctx(&ctx)?;
    let l0 = (((sud - lat0) / dlat).floor().max(0.0) as usize).min(nlat - 1);
    let l1 = (((nord - lat0) / dlat).ceil().max(0.0) as usize + 1).min(nlat);
    let dims = f.variable(&amp).ctx(&ctx)?.shape();
    // Ordre (lat, lon) attendu ; (lon, lat) n'est pas lu.
    if dims != [nlat as u64, colonnes as u64] {
        return Err(format!("{ctx} : {amp} de forme {dims:?}, attendu [{nlat}, {colonnes}]").into());
    }
    let sel = NcSliceInfo {
        selections: vec![
            NcSliceInfoElem::Slice { start: l0 as u64, end: l1 as u64, step: 1 },
            NcSliceInfoElem::Slice { start: 0, end: colonnes as u64, step: 1 },
        ],
    };
    let a = f.read_variable_slice_masked(&amp, &sel).ctx(format!("{ctx} : {amp}"))?;
    let g = f.read_variable_slice_masked(&pha, &sel).ctx(format!("{ctx} : {pha}"))?;
    let lignes = l1 - l0;
    if a.len() != lignes * colonnes || g.len() != a.len() {
        return Err(format!("{ctx} : fenêtre de {} valeurs, {} attendues", a.len(), lignes * colonnes).into());
    }
    let (mut re, mut im) = (Vec::with_capacity(a.len()), Vec::with_capacity(a.len()));
    for (&a, &g) in a.iter().zip(g.iter()) {
        let ok = g.is_finite() && (0.0..1e5).contains(&a);
        let (s, c) = g.to_radians().sin_cos();
        re.push(if ok { a * mm * c } else { f64::NAN });
        im.push(if ok { a * mm * s } else { f64::NAN });
    }
    Ok(Fenetre { lat0, dlat, lon0, dlon, colonnes, l0, lignes, re, im })
}

impl Fenetre {
    fn valeur(&self, l: i64, c: i64) -> Option<(f64, f64)> {
        let l = usize::try_from(l - self.l0 as i64).ok().filter(|l| *l < self.lignes)?;
        let c = c.rem_euclid(self.colonnes as i64) as usize;
        let k = l * self.colonnes + c;
        self.re[k].is_finite().then(|| (self.re[k], self.im[k]))
    }

    /// Constante au point `g` : (amplitude mm, retard de phase degrés).
    fn au_point(&self, g: Geo) -> Option<(f64, f64)> {
        let y = (g.lat - self.lat0) / self.dlat;
        let x = (g.lon - self.lon0).rem_euclid(360.0) / self.dlon;
        let (l, c) = (y.floor() as i64, x.floor() as i64);
        let (fy, fx) = (y - l as f64, x - c as f64);
        let coins =
            [(0, 0, (1.0 - fx) * (1.0 - fy)), (0, 1, fx * (1.0 - fy)), (1, 0, (1.0 - fx) * fy), (1, 1, fx * fy)];
        let mut z = coins.iter().filter_map(|&(dl, dc, w)| self.valeur(l + dl, c + dc).map(|v| (v, w)));
        let (mut s, mut w) = ((0.0, 0.0), 0.0);
        for ((re, im), p) in z.by_ref() {
            s = (s.0 + re * p, s.1 + im * p);
            w += p;
        }
        let v = if w > 1e-9 {
            (s.0 / w, s.1 / w)
        } else {
            // Point valide le plus proche, par anneaux.
            let (lr, cr) = (y.round() as i64, x.round() as i64);
            (1..=RAYON).find_map(|r| {
                let mut meilleur: Option<(i64, (f64, f64))> = None;
                for dl in -r..=r {
                    for dc in -r..=r {
                        if dl.abs().max(dc.abs()) != r {
                            continue;
                        }
                        if let Some(v) = self.valeur(lr + dl, cr + dc) {
                            let d = dl * dl + dc * dc;
                            if meilleur.is_none_or(|m| d < m.0) {
                                meilleur = Some((d, v));
                            }
                        }
                    }
                }
                meilleur.map(|m| m.1)
            })?
        };
        Some((v.0.hypot(v.1), v.1.atan2(v.0).to_degrees().rem_euclid(360.0)))
    }
}

/// f·cos(V+u) et f·sin(V+u) des `ondes`, à `n` pas de [`PAS`] depuis `t0` :
/// `ondes.len()` valeurs par pas, à la suite.
fn arguments(ondes: &[u8], t0: i64, n: usize) -> (Vec<f64>, Vec<f64>) {
    let w = ondes.len().max(1);
    let (mut cs, mut sn) = (vec![0.0; n * w], vec![0.0; n * w]);
    cs.par_chunks_mut(w).zip(sn.par_chunks_mut(w)).enumerate().for_each(|(k, (c, s))| {
        let a = Arguments::new(t0 + k as i64 * PAS);
        for (j, &o) in ondes.iter().enumerate() {
            let (f, vu) = a.ondes[usize::from(o)];
            (c[j], s[j]) = (f * vu.cos(), f * vu.sin());
        }
    });
    (cs, sn)
}

/// Plus haute et plus basse hauteur (cm, relatives au niveau moyen) aux pas de
/// `cs` et `sn` (voir [`arguments`]) ; `ab` : A·cos G et A·sin G de chaque onde.
fn extremes(ab: &[(f64, f64)], cs: &[f64], sn: &[f64]) -> (f64, f64) {
    let (mut haut, mut bas) = (f64::MIN, f64::MAX);
    for (c, s) in cs.chunks_exact(ab.len()).zip(sn.chunks_exact(ab.len())) {
        let h: f64 = ab.iter().zip(c.iter().zip(s)).map(|((a, b), (c, s))| a * c + b * s).sum();
        haut = haut.max(h);
        bas = bas.min(h);
    }
    (haut, bas)
}

/// Marées des tiles côtières de `index`, depuis les fichiers de `fes` (ou ceux
/// de ses dossiers), écrites dans `sortie` (relu avant d'être renommé) ; rend
/// l'empreinte du fichier.
pub fn executer(fes: &[PathBuf], index: &Path, sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let b = std::fs::read(index).ctx(index.display())?;
    let ix = NationalIndex::decode(&b).map_err(|_| format!("{} : index invalide", index.display()))?;
    // Côtières : terre et mer, pas surtout à l'étranger.
    let tiles: Vec<(TileId, Geo)> = ix
        .tiles()
        .iter()
        .filter(|t| t.flags & 3 == 3 && t.flags & 8 == 0)
        .filter_map(|t| Some((t.tile, geo_de(Pos { tile: t.tile, local: [0.0, 0.0] })?)))
        .collect();
    let constantes = constantes(fes, &tiles)?;
    let lecture = t0.elapsed().as_secs_f64();
    let m = assembler(constantes)?;
    let b = m.encode(|c| zstd::bulk::compress(c, 19).unwrap_or_default());
    if Marees::decode(&b).ok().as_ref() != Some(&m) {
        return Err("marées : relu différent de l'écrit".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let marnage = m.tiles().iter().map(|c| i32::from(c.plus_haute) - i32::from(c.plus_basse)).max().unwrap_or(0);
    println!(
        "marées : {} tiles côtières, {} avec marée, {} ondes ; marnage maximal {:.2} m ; lecture {lecture:.1} s, total {:.1} s ; {:.2} Mo",
        tiles.len(),
        m.tiles().len(),
        m.ondes().len(),
        f64::from(marnage) / 100.0,
        t0.elapsed().as_secs_f64(),
        b.len() as f64 / 1e6
    );
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}

/// Ondes du fichier et constantes (amplitude mm, phase 1/100°) de chaque tile
/// qui en a, dans l'ordre des ondes.
pub type Releve = (Vec<u8>, Vec<(TileId, Vec<(u16, u16)>)>);

/// Constantes de FES2022 au centre de chaque tile.
pub fn constantes(fes: &[PathBuf], tiles: &[(TileId, Geo)]) -> Res<Releve> {
    let fichiers = fichiers(fes)?;
    // Une bande de latitudes par territoire (zone de projection).
    let mut bandes: Vec<(u8, f64, f64)> = Vec::new();
    for (t, g) in tiles {
        match bandes.iter_mut().find(|b| b.0 == t.zone()) {
            Some(b) => (b.1, b.2) = (b.1.min(g.lat), b.2.max(g.lat)),
            None => bandes.push((t.zone(), g.lat, g.lat)),
        }
    }
    let mut par_tile: Vec<Vec<(u16, u16)>> = vec![Vec::with_capacity(fichiers.len()); tiles.len()];
    let mut manque = vec![false; tiles.len()];
    for lot in fichiers.chunks(LOT) {
        // Dans l'ordre des ondes : chaque tile reçoit ses constantes dans l'ordre du fichier.
        let lus: Vec<Vec<Option<(u16, u16)>>> = lot
            .par_iter()
            .map(|(_, chemin)| {
                let fenetres = fenetres(chemin, &bandes)?;
                Ok(tiles
                    .par_iter()
                    .map(|(t, g)| {
                        let f = &fenetres.iter().find(|f| f.0 == t.zone())?.1;
                        let (a, p) = f.au_point(*g)?;
                        Some((a.round().min(65_535.0) as u16, ((p * 100.0).round() as u16) % 36_000))
                    })
                    .collect())
            })
            .collect::<Res<_>>()?;
        for v in lus {
            for (k, v) in v.into_iter().enumerate() {
                match v {
                    Some(c) => par_tile[k].push(c),
                    None => manque[k] = true,
                }
            }
        }
    }
    let sans: Vec<String> = tiles
        .iter()
        .zip(&manque)
        .filter(|(_, m)| **m)
        .map(|((t, _), _)| format!("{}:{}", t.zone(), t.zone_ix()))
        .collect();
    if !sans.is_empty() {
        println!(
            "marées : {} tiles sans valeur à {RAYON} mailles (laissées sans marée), dont {}",
            sans.len(),
            sans.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let ondes = fichiers.iter().map(|(k, _)| *k as u8).collect();
    let out = tiles.iter().zip(par_tile).zip(manque).filter(|(_, m)| !m).map(|(((t, _), c), _)| (*t, c)).collect();
    Ok((ondes, out))
}

/// Fichier des marées : extrêmes du [`CYCLE`] calculés pour chaque tile.
pub fn assembler(releve: Releve) -> Res<Marees> {
    assembler_sur(releve, CYCLE)
}

/// Fichier des marées, extrêmes calculés sur `cycle` (ms UTC), une tranche à la fois.
fn assembler_sur((ondes, tiles): Releve, cycle: (i64, i64)) -> Res<Marees> {
    if ondes.is_empty() || tiles.iter().any(|(_, o)| o.len() != ondes.len()) {
        return Err("marées : constantes incomplètes".into());
    }
    // A·cos(V + u − G) = A·cos G·cos(V + u) + A·sin G·sin(V + u), en cm.
    let ab: Vec<Vec<(f64, f64)>> = tiles
        .iter()
        .map(|(_, o)| {
            o.iter()
                .map(|&(a, g)| {
                    let (s, c) = (f64::from(g) / 100.0).to_radians().sin_cos();
                    (f64::from(a) / 10.0 * c, f64::from(a) / 10.0 * s)
                })
                .collect()
        })
        .collect();
    let mut ext = vec![(f64::MIN, f64::MAX); tiles.len()];
    let mut t = cycle.0;
    while t < cycle.1 {
        let fin = (t + TRANCHE).min(cycle.1);
        let (cs, sn) = arguments(&ondes, t, ((fin - t) / PAS) as usize);
        ext.par_iter_mut().zip(&ab).for_each(|(e, ab)| {
            let (h, b) = extremes(ab, &cs, &sn);
            *e = (e.0.max(h), e.1.min(b));
        });
        t = fin;
    }
    let cm = |x: f64| x.round().clamp(-32_000.0, 32_000.0) as i16;
    let tiles: Vec<Constantes> = tiles
        .into_iter()
        .zip(ext)
        .map(|((tile, o), (h, b))| Constantes { tile, niveau_moyen: 0, plus_haute: cm(h), plus_basse: cm(b), ondes: o })
        .collect();
    Marees::new(ondes, tiles).ctx("marées : tile en double")
}

/// Minuit UTC d'un jour `AAAA-MM-JJ` (ms depuis 1970 ; algorithme de
/// H. Hinnant, days_from_civil).
pub fn jour(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let (y, m, d): (i64, i64, i64) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    if it.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use netcdf_writer::{NcFileBuilder, NcWriteFormat, NcWriteOptions};

    /// Grille au 1/2 degré de 40° N à 52° N, toutes longitudes de 0 à 360 :
    /// amplitude 200 cm et phase `phase` partout, sauf la terre (fill) à l'est
    /// de 10° E.
    fn ecrire(chemin: &Path, phase: impl Fn(f64) -> f32) {
        let (lats, lons): (Vec<f64>, Vec<f64>) =
            ((0..25).map(|k| 40.0 + k as f64 * 0.5).collect(), (0..720).map(|k| k as f64 * 0.5).collect());
        let mut b = NcFileBuilder::new();
        let dl = b.add_dimension("lat", lats.len() as u64).unwrap();
        let dc = b.add_dimension("lon", lons.len() as u64).unwrap();
        let vl = b.add_variable::<f64>("lat", &[dl]).unwrap();
        let vc = b.add_variable::<f64>("lon", &[dc]).unwrap();
        let va = b.add_variable::<f32>("amplitude", &[dl, dc]).unwrap();
        let vp = b.add_variable::<f32>("phase", &[dl, dc]).unwrap();
        b.add_variable_attribute(va, "units", netcdf_reader::NcAttrValue::Chars("cm".into())).unwrap();
        b.set_variable_fill_value(va, 1e10f32).unwrap();
        b.set_variable_fill_value(vp, 1e10f32).unwrap();
        b.set_variable_deflate(va, Some(4), true).unwrap();
        b.write_variable(vl, &lats).unwrap();
        b.write_variable(vc, &lons).unwrap();
        let mut a: Vec<f32> = Vec::new();
        let mut p = Vec::new();
        for _ in &lats {
            for &lon in &lons {
                let terre = (10.0..20.0).contains(&lon);
                a.push(if terre { 1e10 } else { 200.0 });
                p.push(if terre { 1e10 } else { phase(lon) });
            }
        }
        b.write_variable(va, &a).unwrap();
        b.write_variable(vp, &p).unwrap();
        let f = std::fs::File::create(chemin).unwrap();
        b.write(f, NcWriteOptions { format: NcWriteFormat::Nc4 }).unwrap();
    }

    /// Compresse `chemin` en `<chemin>.xz` et supprime l'original.
    fn compresser(chemin: &Path) {
        let mut x = std::path::PathBuf::from(chemin).into_os_string();
        x.push(".xz");
        let o = std::fs::File::create(&x).unwrap();
        let mut w = lzma_rust2::XzWriter::new(o, lzma_rust2::XzOptions::with_preset(1)).unwrap();
        std::io::Write::write_all(&mut w, &std::fs::read(chemin).unwrap()).unwrap();
        w.finish().unwrap();
        std::fs::remove_file(chemin).unwrap();
    }

    #[test]
    fn jours() {
        assert_eq!(jour("1970-01-01"), Some(0));
        assert_eq!(jour("2026-01-01"), Some(CYCLE.0));
        assert_eq!(jour("2045-01-01"), Some(CYCLE.1));
        assert_eq!(jour("2026-13-01"), None);
        // Le cycle couvre le cycle nodal de 18,61 ans, et se découpe en pas entiers.
        assert!(CYCLE.1 - CYCLE.0 > (18.61 * 365.25 * 86_400_000.0) as i64);
        assert_eq!((CYCLE.1 - CYCLE.0) % PAS, 0);
        assert_eq!(TRANCHE % PAS, 0);
    }

    #[test]
    fn lecture_et_interpolation() {
        let d = std::env::temp_dir().join(format!("marees-{}", std::process::id()));
        std::fs::create_dir_all(d.join("ocean_tide_extrapolated")).unwrap();
        for o in ESSENTIELLES {
            // Phase 359° à l'ouest du méridien d'origine, 1° à l'est : 0° au méridien.
            let f = d.join("ocean_tide_extrapolated").join(format!("{}_fes2022.nc", o.to_lowercase()));
            ecrire(&f, |lon| if lon >= 180.0 { 359.0 } else { 1.0 });
            // Comme servis par AVISO+ : M2 en xz, les autres en clair.
            if o == "M2" {
                compresser(&f);
            }
        }
        // Le masque, même illisible, est ignoré.
        std::fs::write(d.join("ocean_tide_extrapolated/mask_fes2022B.nc.xz"), b"pas un masque").unwrap();
        let f = fichiers(std::slice::from_ref(&d)).unwrap();
        assert_eq!(f.len(), ESSENTIELLES.len());
        assert!(f.iter().any(|(_, p)| p.ends_with("m2_fes2022.nc.xz")));
        let g = |lat, lon| Geo { lat, lon };
        let tiles = [
            (TileId { ix: 1, iy: 1 }, g(48.0, -1.0)),
            (TileId { ix: 2, iy: 1 }, g(48.0, -0.25)),
            (TileId { ix: 3, iy: 1 }, g(48.0, 10.1)),
            (TileId { ix: 4, iy: 1 }, g(48.0, 15.0)),
        ];
        let (ondes, c) = constantes(std::slice::from_ref(&d), &tiles).unwrap();
        assert_eq!(ondes.len(), ESSENTIELLES.len());
        // La tile au milieu de la terre (à plus de 5 mailles) n'a pas de marée.
        assert_eq!(c.iter().map(|x| x.0.ix).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(c[0].1[0], (2000, 35_900));
        // Entre 359,5° W et 0° : moyenne complexe de 359° et 1°, soit 0° (et non 180°).
        assert_eq!(c[1].1[0], (2000, 0));
        // Juste à l'est de 10° E : le voisin océanique.
        assert_eq!(c[2].1[0], (2000, 100));
        // Cycle entier : huit ondes de 2 m, presque en phase par moments.
        let m = assembler((ondes.clone(), c.clone())).unwrap();
        let t = &m.tiles()[0];
        assert!(t.plus_haute > 1000 && t.plus_basse < -1000 && t.plus_haute <= 1800, "{t:?}");
        // Un an et une semaine, soit deux tranches : mêmes extrêmes que d'un seul tenant.
        let an = (CYCLE.0, CYCLE.0 + TRANCHE + 7 * 86_400_000);
        let t = assembler_sur((ondes.clone(), c.clone()), an).unwrap().tiles()[0].clone();
        let (cs, sn) = arguments(&ondes, an.0, ((an.1 - an.0) / PAS) as usize);
        let ab: Vec<(f64, f64)> = c[0]
            .1
            .iter()
            .map(|&(a, g)| {
                let (s, co) = (f64::from(g) / 100.0).to_radians().sin_cos();
                (f64::from(a) / 10.0 * co, f64::from(a) / 10.0 * s)
            })
            .collect();
        let (h, b) = extremes(&ab, &cs, &sn);
        assert_eq!((t.plus_haute, t.plus_basse), (h.round() as i16, b.round() as i16));
        assert!(assembler_sur((ondes, vec![(c[0].0, c[0].1[1..].to_vec())]), an).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
