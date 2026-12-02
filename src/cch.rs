//! Structure CCH du graphe national (A-07, B-03, P-09) : construite une fois par
//! la chaîne, relue par le serveur au lieu d'être refaite à chaque démarrage
//! (France : 20 s et environ 2,5 Go de pic en moins).
//!
//! Format : `CCH_STRC` version 1 de la crate `cch` (celui de RoutingKit), écrit
//! par `Cch::save_struct`, **non compressé** : le serveur le relit par `mmap`
//! (`CchBundle::open`, requêtes sans copie) ou dans le tas (`Cch::load_struct`,
//! personnalisation). Entrée : les arcs du graphe rangés par nœud de départ
//! ([`graphe::arcs`] : l'arc d'entrée `p` est la position `p`), ordre de
//! contraction `RoadGraph::order`. Analogie : la chaîne livre l'arbre de
//! routage déjà agrégé ; le serveur n'y applique que ses coûts de liens.
//!
//! La structure ne dépend que du graphe : elle est reprise d'une publication
//! dont le graphe a la même empreinte.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use ::cch::graph::Graph;
use ::cch::{Cch, CchBundle};
use beta1_common::graph::RoadGraph;

use crate::erreur::{Contexte, Res};
use crate::graphe;

/// Nom du fichier dans la publication.
pub const FICHIER: &str = "cch.bin";

/// En-tête `CCH_STRC` : nombres de nœuds, d'arcs CCH et d'arcs d'entrée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entete {
    pub noeuds: u64,
    pub arcs_cch: u64,
    pub arcs_entree: u64,
}

/// Lit l'en-tête (40 octets) d'un fichier `CCH_STRC` version 1.
pub fn entete(b: &[u8]) -> Res<Entete> {
    const MAGIC: u64 = 0x4343_485F_5354_5243;
    let mot = |i: usize| -> Res<u64> {
        let o: [u8; 8] = b.get(i..i + 8).and_then(|s| s.try_into().ok()).ctx("en-tête CCH tronqué")?;
        Ok(u64::from_le_bytes(o))
    };
    if mot(0)? != MAGIC || mot(8)? & 0xFFFF_FFFF != 1 {
        return Err("en-tête CCH : magie ou version inattendue".into());
    }
    Ok(Entete { noeuds: mot(16)?, arcs_cch: mot(24)?, arcs_entree: mot(32)? })
}

/// Vérifie que la structure correspond au graphe (nœuds, arcs d'entrée).
pub fn accorde(e: &Entete, g: &RoadGraph) -> bool {
    e.noeuds == g.node_count() as u64 && e.arcs_entree == 2 * g.edge_count() as u64
}

/// Structure CCH du graphe (arcs rangés par nœud de départ, ordre livré).
pub fn construire(g: &RoadGraph) -> Cch {
    let (debut, arc, tete) = graphe::arcs(g);
    let head = arc.iter().map(|&a| tete[a as usize]).collect();
    let csr = Graph { first_out: debut, head, weight: vec![1; arc.len()] };
    Cch::build(&csr, &g.order)
}

/// Empreinte d'un fichier : 16 premiers chiffres hexadécimaux du BLAKE3, lu par blocs.
pub fn empreinte(f: &Path) -> Res<String> {
    let mut h = blake3::Hasher::new();
    let mut r = fs::File::open(f).ctx(f.display())?;
    let mut tampon = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut tampon).ctx(f.display())?;
        if n == 0 {
            break;
        }
        h.update(&tampon[..n]);
    }
    Ok(h.finalize().to_hex()[..16].to_string())
}

/// Construit la structure du graphe `graphe` et l'écrit dans `sortie`, puis la
/// relit par `mmap` comme le serveur : mêmes tableaux que la structure construite.
/// Rend l'empreinte du fichier.
pub fn executer(graphe: &Path, sortie: &Path) -> Res<String> {
    let t0 = std::time::Instant::now();
    let dire = |m: &str| println!("{:7.1} s  {m}", t0.elapsed().as_secs_f64());
    let b = fs::read(graphe).ctx(graphe.display())?;
    let g = RoadGraph::decode(&b).ctx("graphe illisible")?;
    drop(b);
    dire(&format!("graphe : {} nœuds, {} arêtes", g.node_count(), g.edge_count()));
    let c = construire(&g);
    dire(&format!("structure : {} arcs CCH", c.cch_arc_count()));
    let partiel = sortie.with_extension("partiel");
    c.save_struct(&partiel).ctx(partiel.display())?;
    let mut e = [0u8; 40];
    fs::File::open(&partiel).and_then(|mut f| f.read_exact(&mut e)).ctx(partiel.display())?;
    if !accorde(&entete(&e)?, &g) {
        return Err("structure CCH écrite : en-tête différent du graphe".into());
    }
    let relue = CchBundle::open(&partiel).ctx("relecture de la structure CCH")?;
    let (v, w) = (relue.view(), c.view());
    if v.rank != w.rank
        || v.elimination_tree_parent != w.elimination_tree_parent
        || v.up_first_out != w.up_first_out
        || v.up_head != w.up_head
        || v.down_first_out != w.down_first_out
        || v.down_head != w.down_head
        || v.down_to_up != w.down_to_up
    {
        return Err("structure CCH relue différente".into());
    }
    drop(relue);
    let octets = fs::metadata(&partiel).ctx(partiel.display())?.len();
    fs::rename(&partiel, sortie).ctx(sortie.display())?;
    let empreinte = empreinte(sortie)?;
    dire(&format!("écrite et relue : {:.1} Mo, empreinte {empreinte}", octets as f64 / 1e6));
    Ok(empreinte)
}

/// Ligne `nom valeur` d'un MANIFESTE.
fn ligne(manifeste: &str, nom: &str) -> Option<String> {
    manifeste.lines().find_map(|l| l.strip_prefix(nom)?.strip_prefix(' ').map(|v| v.trim().to_owned()))
}

/// Structure CCH d'une publication complète, autre que `courante`, dont le
/// graphe a l'empreinte `graphe` ; son empreinte (ligne `cch` du MANIFESTE) est
/// vérifiée sur le fichier avant reprise.
pub fn trouver(tiles: &Path, courante: &str, graphe: &str) -> Option<PathBuf> {
    let mut noms: Vec<String> =
        fs::read_dir(tiles).ok()?.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    noms.sort();
    noms.into_iter().filter(|n| crate::orchestre::publication_valide(n) && n != courante).find_map(|n| {
        let p = tiles.join(n);
        let m = fs::read_to_string(p.join("MANIFESTE")).ok()?;
        let f = p.join(FICHIER);
        let e = ligne(&m, "cch")?;
        (p.join("COMPLET").is_file()
            && ligne(&m, "graphe").as_deref() == Some(graphe)
            && fs::symlink_metadata(&f).is_ok_and(|m| m.is_file())
            && empreinte(&f).ok().as_deref() == Some(e.as_str()))
        .then_some(f)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Petit graphe : un carré et sa diagonale, plus un nœud isolé.
    fn graphe() -> RoadGraph {
        RoadGraph {
            nodes: vec![[0, 0], [16, 0], [16, 16], [0, 16], [64, 64]],
            u: vec![0, 1, 2, 3, 0],
            v: vec![1, 2, 3, 0, 2],
            order: vec![4, 1, 3, 0, 2],
            ..Default::default()
        }
    }

    #[test]
    fn ecrite_relue() {
        let d = std::env::temp_dir().join(format!("beta1-cch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let g = graphe();
        let c = construire(&g);
        let f = d.join(FICHIER);
        c.save_struct(&f).unwrap();
        let b = fs::read(&f).unwrap();
        let e = entete(&b).unwrap();
        assert!(accorde(&e, &g));
        assert_eq!(e.arcs_cch, c.cch_arc_count() as u64);
        // Relue dans le tas : même personnalisation, mêmes chemins.
        let relue = Cch::load_struct(&f).unwrap();
        let (debut, arc, tete) = graphe::arcs(&g);
        let poids: Vec<u32> = arc.iter().map(|&a| 10 + a).collect();
        let (m1, m2) = (c.customize(&poids), relue.customize(&poids));
        assert_eq!((m1.forward.clone(), m1.backward.clone()), (m2.forward, m2.backward));
        let bundle = CchBundle::open(&f).unwrap();
        let chemin = ::cch::node_path(&bundle.view(), &m1.view(), 1, 3);
        assert!(matches!(chemin.as_deref(), Some([1, _, 3])), "{chemin:?}");
        assert_eq!(debut.len(), 6);
        assert_eq!(tete.len(), 10);
        // Réécrite à l'identique.
        let f2 = d.join("bis.bin");
        relue.save_struct(&f2).unwrap();
        assert_eq!(fs::read(&f2).unwrap(), b);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn reprise() {
        let r = std::env::temp_dir().join(format!("beta1-cch-reprise-{}", std::process::id()));
        let _ = fs::remove_dir_all(&r);
        let publier = |nom: &str, graphe: &str, contenu: &[u8], complete: bool| {
            let p = r.join(nom);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join(FICHIER), contenu).unwrap();
            let e = empreinte(&p.join(FICHIER)).unwrap();
            fs::write(p.join("MANIFESTE"), format!("publication {nom}\ngraphe {graphe}\ncch {e}\n")).unwrap();
            if complete {
                fs::write(p.join("COMPLET"), "").unwrap();
            }
            p
        };
        publier("00000000aaaaaaaa", "autre", b"a", true);
        publier("00000000bbbbbbbb", "g1", b"b", false);
        let bonne = publier("00000000cccccccc", "g1", b"c", true);
        let abimee = publier("00000000dddddddd", "g1", b"d", true);
        fs::write(abimee.join(FICHIER), b"x").unwrap();
        assert_eq!(trouver(&r, "courante", "g1"), Some(bonne.join(FICHIER)));
        assert_eq!(trouver(&r, "00000000cccccccc", "g1"), None, "ni elle-même, ni abîmée, ni incomplète");
        assert_eq!(trouver(&r, "courante", "g2"), None);
        let _ = fs::remove_dir_all(&r);
    }

    #[test]
    fn entete_refuse() {
        assert!(entete(&[0u8; 40]).is_err());
        assert!(entete(&[0u8; 10]).is_err());
    }

    #[test]
    fn lignes_du_manifeste() {
        let m = "publication x\ngraphe abc\ncch def\ncarte 1\n";
        assert_eq!(ligne(m, "cch").as_deref(), Some("def"));
        assert_eq!(ligne(m, "graphe").as_deref(), Some("abc"));
        assert_eq!(ligne(m, "index"), None);
    }
}
