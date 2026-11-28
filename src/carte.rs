//! Pyramide de la carte de fond (`carte/`, format de `beta1_common::carte`),
//! portée de P-26 `cartographier` : niveau 0 depuis les tiles, puis chaque
//! niveau par réduction du précédent (C-02, C-03).
//!
//! Le niveau 0 se fait par bloc de 16 × 16 tiles : un paquet de tiles par
//! département qui touche le bloc, lu d'un trait (lecture séquentielle, la
//! bonne sur des disques à plateaux), un paquet de carte écrit. Chaque niveau
//! au-dessus relit les quatre paquets du niveau inférieur qui le couvrent :
//! la mémoire reste celle de quelques paquets.

use std::collections::BTreeMap;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use beta1_common::carte::{self, H, N, NIVEAUX, Tuile};
use beta1_common::geo::TileId;
use beta1_common::tile::codes::{OCC_FOREIGN, OCC_FORESHORE, OCC_SALT, OCC_SEA, OCC_WATER};
use beta1_common::tile::sections::{self, GRID};
use beta1_common::tile::{self, HEADER, PACK_SIDE, SectionId, pack_index_len, relief};
use rayon::prelude::*;

use crate::erreur::{Contexte, Res};

/// Version de la production de la carte : à monter à tout changement de sa sortie.
pub const VERSION: u32 = 1;
/// Fichier de version, dans `carte/` : une carte d'une autre version n'est pas reprise.
pub const FICHIER_VERSION: &str = "VERSION";

/// Contenu de [`FICHIER_VERSION`].
pub fn version() -> String {
    format!("carte {VERSION} format-tile {}\n", tile::VERSION)
}

/// Tuile du niveau 0 d'une tile (octets de la tile, empreinte déjà contrôlée par la chaîne).
pub fn niveau0(octets: &[u8]) -> Res<Tuile> {
    let t = tile::decode(octets, false).map_err(|_| "tile illisible")?;
    let section = |s: SectionId| t.section(s).map_err(|_| format!("section {} illisible", s.name()));
    let occ = match section(SectionId::Occupation)? {
        Some(b) => sections::occupation(&b).map_err(|_| "occupation invalide")?.to_vec(),
        None => vec![OCC_SEA; GRID * GRID],
    };
    let franchissable = match section(SectionId::Passable)? {
        Some(b) => Some(sections::passable(&b).map_err(|_| "franchissable invalide")?),
        None => None,
    };
    let communes = match section(SectionId::Communes)? {
        Some(b) => Some(sections::communes(&b).map_err(|_| "communes invalides")?),
        None => None,
    };
    let mut o = Tuile::vide();
    // Pixel de 4 m = 2 × 2 cases de 2 m (j = 0 au sud dans les cases, au nord dans la tuile).
    for j in 0..N {
        for i in 0..N {
            let (ci, cj) = (i * 2, j * 2);
            let q = [(ci, cj), (ci + 1, cj), (ci, cj + 1), (ci + 1, cj + 1)];
            let k = cj * GRID + ci;
            let oc = occ[k];
            let bati = franchissable.as_ref().is_some_and(|f| q.iter().any(|&(a, b)| !f.get(a, b)));
            let cl = if oc == OCC_FOREIGN {
                carte::HORS
            } else if bati {
                carte::BATI
            } else if oc & OCC_SEA != 0 {
                carte::MER
            } else if oc & OCC_FORESHORE != 0 {
                carte::ESTRAN
            } else if q.iter().any(|&(a, b)| occ[b * GRID + a] & (OCC_WATER | OCC_SALT) != 0) {
                carte::EAU
            } else {
                match oc & 0x0F {
                    1..=3 | 10 => carte::BOIS,
                    4 | 9 => carte::PRE,
                    _ => carte::CHAMP,
                }
            };
            let co = match &communes {
                None => carte::SANS_COMMUNE,
                Some(_) if cl == carte::MER || cl == carte::HORS => carte::SANS_COMMUNE,
                Some(c) => match (&c.map, c.fragments.as_slice()) {
                    (Some(m), f) => f.get(usize::from(m[k])).map_or(carte::SANS_COMMUNE, |x| x.code),
                    (None, [f]) => f.code,
                    _ => carte::SANS_COMMUNE,
                },
            };
            let p = (N - 1 - j) * N + i;
            o.classe[p] = cl;
            o.commune[p] = co;
        }
    }
    if let Some(b) = section(SectionId::Network)? {
        let net = sections::network(&b).map_err(|_| "réseau invalide")?;
        for r in net.roads.iter().filter(|r| r.nature <= 5 && r.level >= 0) {
            let (cl, large) = match r.nature {
                0 | 1 => (carte::ROUTE1, true),
                2..=4 => (carte::ROUTE2, true),
                _ => (carte::ROUTE3, false),
            };
            for s in r.points.windows(2) {
                let n = ((s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1]) / 2.0).ceil().max(1.0) as usize;
                for q in 0..=n {
                    let f = q as f32 / n as f32;
                    let (x, y) = (s[0][0] + (s[1][0] - s[0][0]) * f, s[0][1] + (s[1][1] - s[0][1]) * f);
                    let (pi, pj) = (((x + 500.0) / 4.0) as i32, N as i32 - 1 - ((y + 500.0) / 4.0) as i32);
                    for (di, dj) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().take(if large { 4 } else { 1 }) {
                        let (a, b) = (pi + di, pj + dj);
                        if a >= 0 && b >= 0 && a < N as i32 && b < N as i32 {
                            let p = b as usize * N + a as usize;
                            if o.classe[p] != carte::HORS {
                                o.classe[p] = o.classe[p].max(cl).min(carte::ROUTE1);
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(b) = section(SectionId::Relief)? {
        let g = relief::decode(&b, 2).map_err(|_| "relief invalide")?;
        for j in 0..H {
            for i in 0..H {
                let cm = g.get(i * 10, j * 10);
                let dm = if cm == relief::NONE { 0 } else { (cm / 10).clamp(0, i32::from(i16::MAX)) };
                o.alt[j * H + i] = dm as i16;
            }
        }
    }
    Ok(o)
}

/// Entrées de l'index d'un paquet et zone de ses tiles (en-tête de la première).
fn index_paquet(f: &Path) -> Res<(u8, Vec<tile::PackEntry>)> {
    let fic = std::fs::File::open(f).ctx(f.display())?;
    let mut b = vec![0; pack_index_len((PACK_SIDE * PACK_SIDE) as usize) + HEADER];
    let mut n = 0;
    while n < b.len() {
        match fic.read_at(&mut b[n..], n as u64).ctx(f.display())? {
            0 => break,
            k => n += k,
        }
    }
    b.truncate(n);
    let e = tile::decode_pack_index(&b).map_err(|_| format!("{} : index de paquet invalide", f.display()))?;
    let zone = match e.first() {
        Some(p) => b
            .get(p.offset as usize..)
            .and_then(|h| tile::decode_header(h).ok())
            .map(|h| h.zone)
            .ok_or_else(|| format!("{} : en-tête de la première tile", f.display()))?,
        None => 0,
    };
    Ok((zone, e))
}

/// Tiles d'un paquet qui tombent dans un bloc : (tile, décalage, taille).
type Entrees = Vec<(TileId, u64, u32)>;
/// Bloc de 16 × 16 tiles → paquets de tiles qui le touchent.
type Blocs = BTreeMap<(i32, i32), Vec<(PathBuf, Entrees)>>;

/// Paquet de carte : tuiles (repère dans le niveau) encodées.
fn ecrire_paquet(f: &Path, tuiles: &BTreeMap<(i32, i32), Vec<u8>>) -> Res<()> {
    let v: Vec<(i32, i32, &[u8])> = tuiles.iter().map(|(&(x, y), b)| (x, y, b.as_slice())).collect();
    let partiel = f.with_extension("partiel");
    std::fs::write(&partiel, tile::encode_pack(&v)).ctx(partiel.display())?;
    std::fs::rename(&partiel, f).ctx(f.display())
}

fn lire_paquet(f: &Path) -> Res<BTreeMap<(i32, i32), Tuile>> {
    let b = std::fs::read(f).ctx(f.display())?;
    let e = tile::decode_pack_index(&b).map_err(|_| format!("{} : index invalide", f.display()))?;
    e.iter()
        .map(|p| {
            let o = b.get(p.offset as usize..p.offset as usize + p.len as usize).ctx("tuile hors du paquet")?;
            Ok(((p.ix, p.iy), Tuile::decode(o).map_err(|_| format!("{} : tuile illisible", f.display()))?))
        })
        .collect()
}

fn compresser(b: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(b, 12).unwrap_or_default()
}

/// Paquet de carte du bloc (bx, by) au niveau `n`.
pub fn chemin(racine: &Path, n: u32, bx: i32, by: i32) -> PathBuf {
    racine.join(format!("n{n}")).join(format!("{bx}_{by}.p07"))
}

/// Pyramide des départements `dossiers` dans `sortie` (dossier `carte`, créé) ;
/// rend l'empreinte de l'ensemble (16 caractères hexadécimaux).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    // Paquets de tiles par bloc de 16 × 16 (zone comprise dans ix).
    let mut paquets = Vec::new();
    for d in dossiers {
        let dossier = d.join("paquets");
        for e in std::fs::read_dir(&dossier).ctx(dossier.display())? {
            let p = e.ctx(dossier.display())?.path();
            if p.extension().is_some_and(|x| x == "p07") {
                paquets.push(p);
            }
        }
    }
    paquets.sort();
    let lus: Vec<(PathBuf, u8, Vec<tile::PackEntry>)> =
        paquets.par_iter().map(|p| index_paquet(p).map(|(z, e)| (p.clone(), z, e))).collect::<Res<_>>()?;
    let mut blocs: Blocs = BTreeMap::new();
    for (p, z, e) in lus {
        let mut par_bloc: BTreeMap<(i32, i32), Entrees> = BTreeMap::new();
        for x in e {
            let t = TileId::from_zone(z, x.ix, x.iy).ctx(format!("{} : tile hors zone", p.display()))?;
            par_bloc.entry((t.ix.div_euclid(16), t.iy.div_euclid(16))).or_default().push((t, x.offset, x.len));
        }
        for (b, v) in par_bloc {
            blocs.entry(b).or_default().push((p.clone(), v));
        }
    }
    let _ = std::fs::remove_dir_all(sortie);
    std::fs::create_dir_all(sortie.join("n0")).ctx(sortie.display())?;
    let cles: Vec<(i32, i32)> = blocs.keys().copied().collect();
    let octets0: u64 = cles
        .par_iter()
        .map(|&(bx, by)| -> Res<u64> {
            let mut tuiles = BTreeMap::new();
            for (p, entrees) in &blocs[&(bx, by)] {
                let b = std::fs::read(p).ctx(p.display())?;
                for &(t, o, l) in entrees {
                    let octets = b.get(o as usize..o as usize + l as usize).ctx("tile hors du paquet")?;
                    let tu = niveau0(octets).map_err(|e| format!("tile ({}, {}) : {e}", t.ix, t.iy))?;
                    tuiles.insert((t.ix, t.iy), tu.encode(compresser));
                }
            }
            let f = chemin(sortie, 0, bx, by);
            ecrire_paquet(&f, &tuiles)?;
            Ok(std::fs::metadata(&f).ctx(f.display())?.len())
        })
        .collect::<Res<Vec<u64>>>()?
        .into_iter()
        .sum();
    let ntiles: usize = blocs.values().flatten().map(|(_, v)| v.len()).sum();
    println!(
        "niveau 0 : {ntiles} tuiles, {} paquets, {:.1} Mo ({:.0} s)",
        cles.len(),
        octets0 as f64 / 1e6,
        t0.elapsed().as_secs_f64()
    );
    let mut total = octets0;
    let mut precedents: Vec<(i32, i32)> = cles;
    for n in 1..NIVEAUX {
        std::fs::create_dir_all(sortie.join(format!("n{n}"))).ctx(sortie.display())?;
        let mut cles: Vec<(i32, i32)> =
            precedents.iter().map(|&(bx, by)| (bx.div_euclid(2), by.div_euclid(2))).collect();
        cles.sort_unstable();
        cles.dedup();
        let res: Vec<(u64, usize)> = cles
            .par_iter()
            .map(|&(bx, by)| -> Res<(u64, usize)> {
                // Les quatre paquets du niveau inférieur qui couvrent ce bloc.
                let mut filles: BTreeMap<(i32, i32), Tuile> = BTreeMap::new();
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let f = chemin(sortie, n - 1, 2 * bx + dx, 2 * by + dy);
                    if f.exists() {
                        filles.extend(lire_paquet(&f)?);
                    }
                }
                let mut meres: Vec<(i32, i32)> =
                    filles.keys().map(|&(x, y)| (x.div_euclid(2), y.div_euclid(2))).collect();
                meres.dedup();
                meres.sort_unstable();
                meres.dedup();
                let mut tuiles = BTreeMap::new();
                for (x, y) in meres {
                    let f = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| filles.get(&(2 * x + dx, 2 * y + dy)));
                    tuiles.insert((x, y), Tuile::reduire(f, n).encode(compresser));
                }
                let nb = tuiles.len();
                let f = chemin(sortie, n, bx, by);
                ecrire_paquet(&f, &tuiles)?;
                Ok((std::fs::metadata(&f).ctx(f.display())?.len(), nb))
            })
            .collect::<Res<_>>()?;
        let octets: u64 = res.iter().map(|r| r.0).sum();
        total += octets;
        println!(
            "niveau {n} : {} tuiles, {} paquets, {:.1} Mo ({:.0} s)",
            res.iter().map(|r| r.1).sum::<usize>(),
            cles.len(),
            octets as f64 / 1e6,
            t0.elapsed().as_secs_f64()
        );
        precedents = cles;
    }
    // Empreinte : chaque paquet de chaque niveau, dans l'ordre.
    let mut h = blake3::Hasher::new();
    for n in 0..NIVEAUX {
        let d = sortie.join(format!("n{n}"));
        let mut noms: Vec<String> = std::fs::read_dir(&d)
            .ctx(d.display())?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|s| s.ends_with(".p07"))
            .collect();
        noms.sort();
        for nom in noms {
            h.update(format!("n{n}/{nom} ").as_bytes());
            h.update(blake3::hash(&std::fs::read(d.join(&nom)).ctx(&nom)?).as_bytes());
        }
    }
    let empreinte = h.finalize().to_hex()[..16].to_string();
    std::fs::write(sortie.join(FICHIER_VERSION), version()).ctx(FICHIER_VERSION)?;
    std::fs::write(sortie.join("EMPREINTE"), format!("{empreinte}\n")).ctx("EMPREINTE")?;
    println!("carte : {:.1} Mo, {:.0} s", total as f64 / 1e6, t0.elapsed().as_secs_f64());
    Ok(empreinte)
}
