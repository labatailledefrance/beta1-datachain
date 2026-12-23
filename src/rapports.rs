//! Fichier global des communes et rapports d'un département.
//!
//! - `communes.csv` et `communes.bin` (code, nom, population, mairie, voisines), ce dernier
//!   haché avec les paquets ;
//! - `tiles.csv`, `relief.csv`, `etapes.csv`, `controles.txt` et `lieux.csv`.
//!
//! Appelé par la [`chaine`](crate::chaine), dont il ne fait que lire les structures.

use crate::chaine::{ETAPES_TILE, Fusion, P1, PaquetsEcrits, Params, Population, Repartition, Sortie};
use crate::depot;
use crate::erreur::Res;
use crate::geo::TileId;
use crate::gpkg::longueur;
use crate::mesure::Etapes;
use crate::objets::{self, Donnees};
use crate::rangement::Monde;
use crate::tuile::{Ecrivain, Sec};
use beta1_common::tile::codes::commune_code as code_num;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;

// ------------------------------------------------------------ Communes

/// Fichier des communes écrit.
pub struct Communes {
    /// Mairies avec bâtiment, mairies sans bâtiment, communes sans mairie.
    pub mairies: [usize; 3],
    /// Paires de communes voisines.
    pub paires_voisines: usize,
    /// Contenu de `communes.bin` (compressé).
    pub bin: Vec<u8>,
}

/// Fichier global des communes : code, nom, population, mairie, voisines.
pub fn communes(
    p: &Params,
    d: &Donnees,
    m: &Monde,
    p1: &[P1],
    mairies: &BTreeMap<String, (u64, Option<usize>)>,
) -> Res<Communes> {
    let Voisines { adj, plus_grand } = voisines(m, p1);
    let mut fc = File::create(p.sortie.join("communes.csv"))?;
    writeln!(fc, "code,nom,departement,population_bdtopo,habitants_insee,mairie,batiment_mairie,voisines")?;
    let mut hab_commune: BTreeMap<u32, u64> = BTreeMap::new();
    for (i, x) in p1.iter().enumerate() {
        if m.propre[i] {
            for &(c, _, h) in &x.fragments {
                *hab_commune.entry(c).or_default() += h as u64;
            }
        }
    }
    let mut st_mairies = [0usize; 3];
    let mut blob = Ecrivain::default();
    let communes_dept: Vec<&objets::Commune> = d.communes.iter().filter(|c| c.dept == p.dept).collect();
    blob.varint(communes_dept.len() as u64);
    for c in &communes_dept {
        let cn = code_num(&c.code);
        let voisines: Vec<u32> = adj
            .iter()
            .filter_map(|&(a, b)| {
                if a == cn {
                    Some(b)
                } else if b == cn {
                    Some(a)
                } else {
                    None
                }
            })
            .collect();
        let (mairie, bat) = match mairies.get(&c.code) {
            Some((_id, Some(b))) => {
                st_mairies[0] += 1;
                ("mairie".to_string(), d.batiments[*b].id)
            }
            Some((_, None)) => {
                st_mairies[1] += 1;
                ("mairie_sans_batiment".to_string(), plus_grand.get(&cn).map(|v| v.1).unwrap_or(0))
            }
            None => {
                st_mairies[2] += 1;
                ("plus_grand_batiment".to_string(), plus_grand.get(&cn).map(|v| v.1).unwrap_or(0))
            }
        };
        writeln!(
            fc,
            "{},\"{}\",{},{},{},{},{},{}",
            c.code,
            c.nom,
            c.dept,
            c.population,
            hab_commune.get(&cn).copied().unwrap_or(0),
            mairie,
            bat,
            voisines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ")
        )?;
        blob.varint(cn as u64);
        blob.string(&c.nom);
        blob.varint(bat);
        blob.varint(voisines.len() as u64);
        for v in voisines {
            blob.varint(v as u64);
        }
    }
    let communes_bin = crate::zst(&blob.buf, p.niveau)?;
    std::fs::write(p.sortie.join("communes.bin"), &communes_bin)?;
    Ok(Communes { mairies: st_mairies, paires_voisines: adj.len(), bin: communes_bin })
}

/// Communes voisines et plus grand bâtiment de chaque commune, sur toutes les tiles.
struct Voisines {
    /// Paires de communes voisines (le plus petit code d'abord).
    adj: BTreeSet<(u32, u32)>,
    /// Plus grand bâtiment de chaque commune : emprise, identifiant.
    plus_grand: BTreeMap<u32, (f64, u64)>,
}

/// Communes voisines (dans une tile, ou d'une tile à sa voisine est ou nord) et plus grand
/// bâtiment de chaque commune.
fn voisines(m: &Monde, p1: &[P1]) -> Voisines {
    let mut adj: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut plus_grand: BTreeMap<u32, (f64, u64)> = BTreeMap::new();
    for (i, x) in p1.iter().enumerate() {
        adj.extend(x.adj.iter().copied());
        for &(c, e, id, _) in &x.plus_grand {
            let v = plus_grand.entry(c).or_insert((0.0, 0));
            if (e, u64::MAX - id) > (v.0, u64::MAX - v.1) {
                *v = (e, id);
            }
        }
        let t = m.tiles[i];
        for (dx, dy, a, b) in [(1, 0, 1usize, 0usize), (0, 1, 3, 2)] {
            if let Some(&nb) = m.pos.get(&TileId { ix: t.ix + dx, iy: t.iy + dy }) {
                for k in 0..500 {
                    let (u, v) = (x.comm_bords[a][k], p1[nb].comm_bords[b][k]);
                    if u != u32::MAX && v != u32::MAX && u != v {
                        adj.insert((u.min(v), u.max(v)));
                    }
                }
            }
        }
    }
    Voisines { adj, plus_grand }
}

// ------------------------------------------------------------ Rapports

/// Ce que la chaîne a produit pour un département, lu par les rapports.
pub struct Bilan<'a> {
    pub p: &'a Params,
    pub d: &'a Donnees,
    pub m: &'a Monde,
    pub r: &'a Repartition,
    pub pop: &'a Population,
    pub dep: &'a depot::Depot,
    pub rel: &'a BTreeMap<TileId, depot::ReliefTile>,
    pub p1: &'a [P1],
    pub fu: &'a Fusion,
    pub sorties: &'a [Option<Sortie>],
    pub paquets: &'a PaquetsEcrits,
    pub communes: &'a Communes,
    pub et: &'a Etapes,
    pub empreinte: &'a blake3::Hash,
    /// Tiles du département (hors halo).
    pub nprop: usize,
    pub total_s: f64,
    pub rss: f64,
}

/// Écrit les rapports : `tiles.csv`, `relief.csv`, `etapes.csv`, `controles.txt`, `lieux.csv`.
pub fn ecrire(b: &Bilan) -> Res<()> {
    tiles(b)?;
    relief(b)?;
    etapes(b)?;
    controles(b)?;
    lieux(b)
}

/// Type de tile pour l'extrapolation : par habitants, la mer à part.
pub fn type_tile(terre: bool, mer: bool, habitants: u32, part_bati: f64) -> &'static str {
    if !terre {
        return "mer";
    }
    let base = match habitants {
        0 => "vide",
        1..=99 => "rural",
        100..=999 => "bourg",
        1000..=4999 => "urbain",
        _ => "dense",
    };
    if mer && base == "vide" && part_bati < 0.001 {
        return "cote";
    }
    base
}

/// `tiles.csv` : une ligne par tile du département (classement, contenu, zone, tailles des
/// sections, durées des étapes, empreinte).
fn tiles(b: &Bilan) -> Res<()> {
    let mut ft = File::create(b.p.sortie.join("tiles.csv"))?;
    let noms: Vec<&str> = Sec::ALL.iter().map(|s| s.name()).collect();
    write!(
        ft,
        "ix,iy,type,terre,mer,part_bati,nb_bat,habitants,fragments,dist_cote_km,murs_cases,cours,cours_percees,cases_exclues,cases_passages,cases_zone,octets"
    )?;
    for n in &noms {
        write!(ft, ",{n}_brut,{n}_z")?;
    }
    for n in ETAPES_TILE {
        write!(ft, ",ms_{n}")?;
    }
    writeln!(ft, ",empreinte")?;
    for (i, t) in b.m.tiles.iter().enumerate() {
        let Some(s) = &b.sorties[i] else { continue };
        let x = &b.p1[i];
        let terre = x.cases_hors < 250_000;
        let ty = type_tile(terre, x.cases_mer > 0, x.habitants, x.part_bati);
        write!(
            ft,
            "{},{},{},{},{},{:.5},{},{},{},{:.2},{},{},{},{},{},{},{}",
            t.ix,
            t.iy,
            ty,
            terre as u8,
            (x.cases_mer > 0) as u8,
            x.part_bati,
            x.nb_bat,
            x.habitants,
            x.fragments.len(),
            b.m.dist_cote_km[i],
            x.murs_cases,
            s.cours,
            s.cours_percees,
            s.cases_exclues,
            s.cases_passages,
            s.cases_zone,
            s.octets.len()
        )?;
        for sec in Sec::ALL {
            let v = s.tailles.iter().find(|x| x.0 == sec);
            write!(ft, ",{},{}", v.map_or(0, |v| v.1), v.map_or(0, |v| v.2))?;
        }
        let mst = [x.ms[0], x.ms[1], x.ms[2], x.ms[3], x.ms[4], x.ms[5], s.ms[0], s.ms[1], s.ms[2]];
        for v in mst {
            write!(ft, ",{v:.3}")?;
        }
        writeln!(ft, ",{}", &blake3::hash(&s.octets).to_hex()[..16])?;
    }
    Ok(())
}

/// `relief.csv` : sources par tile et raccords.
fn relief(b: &Bilan) -> Res<()> {
    let mut fr = File::create(b.p.sortie.join("relief.csv"))?;
    writeln!(
        fr,
        "ix,iy,source,rge1m,rge5m,sans,rge1_rge5_points,rge1_rge5_moy_cm,rge1_rge5_max_cm,marche_cm,octets_base,octets_fin"
    )?;
    for (t, x) in b.rel {
        let s = &x.stat;
        write!(fr, "{},{},{},{},{},{}", t.ix, t.iy, s.source(), s.part[0], s.part[1], s.part[2])?;
        let c = s.raccord;
        write!(fr, ",{},{:.1},{}", c.0, c.1 as f64 / c.0.max(1) as f64, c.2)?;
        writeln!(fr, ",{},{},{}", s.marche, x.base.len(), x.fin.as_ref().map_or(0, |f| f.len()))?;
    }
    Ok(())
}

/// `etapes.csv` : durée et mémoire de chaque étape, puis de la lecture de chaque couche.
fn etapes(b: &Bilan) -> Res<()> {
    let mut fe = File::create(b.p.sortie.join("etapes.csv"))?;
    writeln!(fe, "etiquette,etape,s,rss_mo,rss_max_mo")?;
    for (n, s, r1, r2) in &b.et.lignes {
        writeln!(fe, "{},{n},{s:.3},{r1:.0},{r2:.0}", b.p.etiquette)?;
    }
    for (n, s, c) in &b.d.ms {
        writeln!(fe, "{},lecture:{n},{:.3},{c},", b.p.etiquette, s / 1e3)?;
    }
    Ok(())
}

/// `controles.txt` : sommes de contrôle de la production (une clé et sa valeur par ligne).
fn controles(b: &Bilan) -> Res<()> {
    let (d, m, p1) = (b.d, b.m, b.p1);
    let mut fk = File::create(b.p.sortie.join("controles.txt"))?;
    controles_batiments_routes(&mut fk, b)?;
    controles_population(&mut fk, b)?;
    let pop_dept: u64 = d.communes.iter().filter(|c| c.dept == b.p.dept).map(|c| c.population as u64).sum();
    writeln!(fk, "population_bdtopo_departement {pop_dept}")?;
    writeln!(fk, "zone_composantes {}", b.fu.composantes)?;
    writeln!(fk, "zone_accessibles {}", b.fu.accessibles)?;
    writeln!(fk, "zone_part_cases {:.5}", b.fu.cases_accessibles as f64 / b.fu.cases_candidates.max(1) as f64)?;
    writeln!(fk, "mairies_avec_batiment {}", b.communes.mairies[0])?;
    writeln!(fk, "mairies_sans_batiment {}", b.communes.mairies[1])?;
    writeln!(fk, "communes_sans_mairie {}", b.communes.mairies[2])?;
    writeln!(fk, "communes_paires_voisines {}", b.communes.paires_voisines)?;
    writeln!(fk, "communes_bin_octets {}", b.communes.bin.len())?;
    controles_bati(&mut fk, b.sorties)?;
    let mut src = [0u64; 4];
    for (t, i) in &m.pos {
        if m.propre[*i] && p1[*i].cases_hors < 250_000 {
            src[b.rel.get(t).map_or(0, |r| r.stat.source()) as usize] += 1;
        }
    }
    writeln!(fk, "relief_terre:sans {}\nrelief_terre:rge1m {}\nrelief_terre:rge5m {}", src[0], src[2], src[3])?;
    writeln!(
        fk,
        "tiles_avec_etranger {}",
        (0..m.tiles.len()).filter(|&i| m.propre[i] && p1[i].cases_hors > p1[i].cases_mer).count()
    )?;
    writeln!(fk, "relief_sources {}", b.dep.sources())?;
    for (k, v) in &b.r.ponts_stats {
        writeln!(fk, "ponts:{k} {v}")?;
    }
    for (k, v) in &d.inconnus {
        writeln!(fk, "inconnu:{k} {v}")?;
    }
    writeln!(fk, "total_s {:.2}", b.total_s)?;
    writeln!(fk, "rss_max_mo {:.0}", b.rss)?;
    Ok(())
}

/// Contrôles : production (empreinte, tiles, paquets), bâtiments (aucun perdu ni compté
/// deux fois) et longueur des routes (découpe sans perte).
fn controles_batiments_routes(fk: &mut File, b: &Bilan) -> Res<()> {
    let (d, m, r, nprop) = (b.d, b.m, b.r, b.nprop);
    let mut ids = BTreeSet::new();
    let mut doublons = 0;
    let mut bat_propres = 0usize;
    let mut bat_halo = 0usize;
    for (i, _) in m.tiles.iter().enumerate() {
        for &k in &r.bat_p[i] {
            if m.propre[i] {
                bat_propres += 1;
                if !ids.insert(d.batiments[k as usize].id) {
                    doublons += 1;
                }
            } else {
                bat_halo += 1;
            }
        }
    }
    let longueur_propres: f64 =
        (0..m.tiles.len()).filter(|&i| m.propre[i]).flat_map(|i| r.routes[i].iter().map(|mo| longueur(&mo.pts))).sum();
    writeln!(fk, "etiquette {}", b.p.etiquette)?;
    writeln!(fk, "threads {}", rayon::current_num_threads())?;
    writeln!(fk, "empreinte {}", b.empreinte.to_hex())?;
    writeln!(fk, "tiles_departement {nprop}")?;
    writeln!(fk, "tiles_halo {}", m.tiles.len() - nprop)?;
    writeln!(fk, "octets_paquets {}", b.paquets.octets)?;
    writeln!(fk, "paquets {}", b.paquets.nombre)?;
    writeln!(fk, "batiments_lus {}", d.batiments.len())?;
    writeln!(fk, "batiments_tiles_departement {bat_propres}")?;
    writeln!(fk, "batiments_tiles_halo {bat_halo}")?;
    writeln!(fk, "batiments_hors_tiles {}", r.bat_hors)?;
    writeln!(fk, "batiments_somme_ok {}", (bat_propres + bat_halo + r.bat_hors == d.batiments.len()) as u8)?;
    writeln!(fk, "batiments_doublons {doublons}")?;
    writeln!(fk, "routes_longueur_source_km {:.3}", r.longueur_routes_src / 1e3)?;
    writeln!(fk, "routes_longueur_morceaux_km {:.3}", r.longueur_routes_morceaux / 1e3)?;
    writeln!(
        fk,
        "routes_ecart_relatif {:.3e}",
        (r.longueur_routes_morceaux - r.longueur_routes_src).abs() / r.longueur_routes_src.max(1.0)
    )?;
    writeln!(fk, "routes_longueur_departement_km {:.3}", longueur_propres / 1e3)?;
    Ok(())
}

/// Contrôles de la population (avec une répartition) : carreaux, habitants sur bâtiments et
/// sur points, par tile du département, du halo et hors tiles, et leur conservation.
fn controles_population(fk: &mut File, b: &Bilan) -> Res<()> {
    let (m, p1) = (b.m, b.p1);
    let n = m.tiles.len();
    let hab_propres: u64 = (0..n).filter(|&i| m.propre[i]).map(|i| p1[i].habitants as u64).sum();
    let hab_halo: u64 = (0..n).filter(|&i| !m.propre[i]).map(|i| p1[i].habitants as u64).sum();
    let hab_frag: u64 = (0..n).filter(|&i| m.propre[i]).flat_map(|i| p1[i].fragments.iter().map(|f| f.2 as u64)).sum();
    let Some(rp) = &b.pop.rep else {
        return Ok(());
    };
    writeln!(fk, "carreaux_fichier {}", b.pop.carreaux_total)?;
    writeln!(fk, "carreaux_zone {}", b.pop.carreaux_lus)?;
    writeln!(fk, "insee_somme_ind {:.1}", rp.somme_ind)?;
    writeln!(fk, "insee_somme_entiers {}", rp.somme_entiers)?;
    let pts: u64 = rp.points.iter().map(|p| p.2 as u64).sum();
    let bats: u64 = rp.par_bat.values().map(|v| *v as u64).sum();
    writeln!(fk, "habitants_sur_batiments {bats}")?;
    writeln!(fk, "habitants_sur_points {pts}")?;
    writeln!(fk, "carreaux_residentiel {}", rp.sur_residentiel)?;
    writeln!(fk, "carreaux_autres_batiments {}", rp.sur_autres)?;
    writeln!(fk, "carreaux_points {}", rp.sur_points)?;
    writeln!(fk, "habitants_tiles_departement {hab_propres}")?;
    writeln!(fk, "habitants_fragments_departement {hab_frag}")?;
    let hp: u64 = (0..n).filter(|&i| m.propre[i]).map(|i| p1[i].hab_points as u64).sum();
    writeln!(fk, "habitants_departement_sur_points {hp}")?;
    writeln!(fk, "habitants_tiles_halo {hab_halo}")?;
    let hors = bats + pts - hab_propres - hab_halo;
    writeln!(fk, "habitants_hors_tiles {hors}")?;
    writeln!(
        fk,
        "population_conservee {}",
        (hab_frag == hab_propres && hab_propres + hab_halo + hors == rp.somme_entiers) as u8
    )?;
    Ok(())
}

/// Contrôles du bâti encodé : emprises nettoyées ou vides, portes, toits, matériaux.
fn controles_bati(fk: &mut File, sorties: &[Option<Sortie>]) -> Res<()> {
    let mut sb = [0u64; 9];
    for s in sorties.iter().flatten() {
        let b = &s.bati;
        for (k, v) in
            [b.nettoyes, b.vides, b.portes[0], b.portes[1], b.portes[2], b.portes[3], b.sans_porte, b.toit, b.materiaux]
                .into_iter()
                .enumerate()
        {
            sb[k] += v as u64;
        }
    }
    for (n, v) in [
        "emprises_nettoyees",
        "emprises_vides",
        "portes_1m",
        "portes_2m",
        "portes_3m",
        "portes_centroide",
        "sans_porte",
        "toit_connu",
        "materiaux_connus",
    ]
    .iter()
    .zip(sb)
    {
        writeln!(fk, "bati:{n} {v}")?;
    }
    Ok(())
}

/// `lieux.csv` : lieux des tiles du département.
fn lieux(b: &Bilan) -> Res<()> {
    let mut fl = File::create(b.p.sortie.join("lieux.csv"))?;
    writeln!(fl, "type,id,nom,detail,ix,iy")?;
    for (i, t) in b.m.tiles.iter().enumerate() {
        if !b.m.propre[i] {
            continue;
        }
        for &k in &b.r.lieux[i] {
            let l = &b.d.lieux[k as usize];
            writeln!(
                fl,
                "\"{}\",{},\"{}\",\"{}\",{},{}",
                objets::TYPES_LIEUX[l.type_ as usize],
                l.id,
                l.nom.replace('"', "'"),
                l.detail.replace('"', "'"),
                t.ix,
                t.iy
            )?;
        }
    }
    Ok(())
}
