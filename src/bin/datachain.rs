//! `datachain` : une publication complète de tiles, de bout en bout (Job du
//! chart `game`, H-06). Voir `beta1_datachain::orchestre` pour les volumes.
//!
//! ```text
//! datachain --sources /donnees/sources --tiles /donnees/tiles --publication <id> [--zones D029,D974] [--sans-marees]
//! ```
//!
//! Les fichiers de FES2022 (marées) sont fournis à la main dans les sources
//! (compte AVISO+, voir le README) ; sans eux, `--sans-marees` publie sans
//! `marees.bin` : la mer reste à son niveau moyen.
//!
//! Idempotent : si `<tiles>/<id>/COMPLET` existe, sort aussitôt ; sinon reprend
//! où il s'était arrêté. Codes de sortie : 0 publication complète, 1 échec.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Mutex;
use std::time::Instant;

use beta1_datachain::cch;
use beta1_datachain::derives;
use beta1_datachain::erreur::{Contexte, Erreur, Res};
use beta1_datachain::manifeste::{self, Source};
use beta1_datachain::nettoyage;
use beta1_datachain::orchestre::{self, Edition, Plan};
use beta1_datachain::rails;
use beta1_datachain::reutilisation;
use beta1_datachain::telechargement::{self, Options};
use clap::Parser;

/// Manifeste embarqué : le digest de l'image couvre les sources.
const MANIFESTE: &str = include_str!("../../sources/manifeste.csv");

#[derive(Parser)]
#[command(version, about = "Publication complète des tiles de La Bataille de France")]
struct Cli {
    /// Volume des sources (et des dérivés).
    #[arg(long)]
    sources: PathBuf,
    /// Volume des tiles.
    #[arg(long)]
    tiles: PathBuf,
    /// Nom de la publication (`[a-z0-9-]`), donné par le chart.
    #[arg(long)]
    publication: String,
    /// Départements (toute la France par défaut).
    #[arg(long, value_delimiter = ',')]
    zones: Vec<String>,
    /// Processus `chaine` en parallèle.
    #[arg(long, default_value_t = 2)]
    processus: usize,
    /// Threads par processus.
    #[arg(long, default_value_t = 8)]
    threads: usize,
    /// Ne rien télécharger : les sources doivent déjà être là.
    #[arg(long)]
    sans_telechargement: bool,
    /// Publier sans marées (sans les fichiers de FES2022, fournis à la main).
    #[arg(long)]
    sans_marees: bool,
    /// Publications complètes gardées en plus de la courante (les plus
    /// récentes) ; les autres sont supprimées une fois celle-ci complète.
    #[arg(long, default_value_t = 1)]
    garder: usize,
    /// Écrire la clé de réutilisation (`CLE`) dans les départements terminés de
    /// la publication existante --publication, produits par une image antérieure
    /// au même code de département (et à sa racine, pour le contrôle et le
    /// graphe, si elle est complète), puis sortir : ils serviront de cache.
    #[arg(long)]
    adopter: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let t0 = Instant::now();
    match executer(&cli) {
        Ok(()) if cli.adopter => ExitCode::SUCCESS,
        Ok(()) => {
            journal(&format!("publication {} complète en {:.0} s", cli.publication, t0.elapsed().as_secs_f64()));
            ExitCode::SUCCESS
        }
        Err(e) => {
            journal(&format!("ÉCHEC : {e}"));
            ExitCode::from(1)
        }
    }
}

fn journal(m: &str) {
    println!("[datachain] {m}");
}

fn executer(cli: &Cli) -> Res<()> {
    if !orchestre::publication_valide(&cli.publication) {
        return Err("--publication : [a-z0-9-], 1 à 64 caractères".into());
    }
    let fin = cli.tiles.join(&cli.publication);
    if cli.adopter {
        return adopter(cli);
    }
    if fin.join("COMPLET").exists() {
        journal(&format!("{} déjà publiée", fin.display()));
        nettoyer(cli);
        return Ok(());
    }
    let travail = cli.tiles.join(format!("{}.partiel", cli.publication));
    for d in ["national", "departements", "journaux"] {
        fs::create_dir_all(travail.join(d)).ctx(travail.display())?;
    }

    // 1. Sources choisies : départements demandés et sources nationales (FES2022
    // sauf --sans-marees).
    let toutes = manifeste::lire(MANIFESTE).map_err(|e| Erreur(e.to_string()))?;
    let choisies: Vec<Source> = toutes
        .into_iter()
        .filter(|s| s.zone == "FRANCE" || cli.zones.is_empty() || cli.zones.contains(&s.zone))
        .filter(|s| !(cli.sans_marees && s.ressource == "FES"))
        .collect();
    if let Some(z) = cli.zones.iter().find(|z| !choisies.iter().any(|s| &s.zone == *z)) {
        return Err(format!("{z} absent du manifeste").into());
    }
    let octets: u64 = choisies.iter().map(|s| s.octets).sum();
    journal(&format!("{} fichiers de sources, {:.1} Go", choisies.len(), octets as f64 / 1e9));
    if cli.sans_telechargement {
        for s in &choisies {
            let c = s.chemin(&cli.sources);
            if !c.exists() {
                return Err(format!("source absente : {}", c.display()).into());
            }
            if s.a_la_main() {
                telechargement::verifier(s, &c).map_err(|e| format!("{} : {e}", c.display()))?;
            }
        }
    } else {
        let b = telechargement::telecharger(&choisies, &Options::nouvelles(cli.sources.clone()));
        journal(&format!("sources : {} reçues, {} déjà là, {} échecs", b.recus, b.presents, b.echecs.len()));
        if !b.echecs.is_empty() {
            return Err("téléchargement incomplet (relancer : la reprise est automatique)".into());
        }
    }
    let plan = orchestre::planifier(&choisies, &cli.sources).map_err(Erreur)?;

    // 2. Dérivés, réutilisés d'une publication à l'autre.
    let chaine = binaire("chaine")?;
    let journaux = travail.join("journaux");
    parallele(cli.processus, &plan.extractions, |e| {
        lancer(
            &chaine,
            &["extraire".into(), "--source".into(), arg(&e.fichiers[0]), "--sortie".into(), arg(&e.sortie)],
            e,
            &journaux,
            1,
        )
    })?;
    parallele(cli.processus, &plan.reliefs, |e| {
        let mut a = vec!["relief".into(), "--source".into()];
        a.extend(e.fichiers.iter().map(|f| arg(f)));
        a.extend(["--sortie".into(), arg(&e.sortie)]);
        lancer(&chaine, &a, e, &journaux, cli.threads)
    })?;
    let insee1k = extraire_insee1k(&plan, &cli.sources)?;

    // 3. Référence nationale de chaque zone (communes, côtes).
    let mut zones: Vec<u8> = plan.departements.values().map(|d| d.0).collect();
    zones.sort();
    zones.dedup();
    for z in &zones {
        let sortie = travail.join(format!("national/z{z}.bin"));
        if sortie.exists() {
            continue;
        }
        let mut a = vec!["national".into(), "--source".into()];
        a.extend(plan.departements.values().filter(|d| d.0 == *z).map(|d| arg(&d.1)));
        let partiel = sortie.with_extension("partiel");
        a.extend(["--sortie".into(), arg(&partiel)]);
        executer_commande(&chaine, &a, &journaux.join(format!("national-z{z}.log")), cli.threads)?;
        fs::rename(&partiel, &sortie).ctx(sortie.display())?;
        journal(&format!("national z{z} : fait"));
    }

    // 4. Départements : un processus chacun.
    // Un département de même clé dans une autre publication du volume est
    // repris par liens physiques (voir `reutilisation`).
    let relief = cli.sources.join("derives/relief");
    let depts: Vec<(&String, &(u8, PathBuf))> = plan.departements.iter().collect();
    parallele(cli.processus, &depts, |(d, (z, gpkg))| {
        let sortie = travail.join("departements").join(d);
        if sortie.join("controles.txt").exists() {
            return Ok(());
        }
        let partiel = travail.join("departements").join(format!("{d}.partiel"));
        let _ = fs::remove_dir_all(&partiel);
        let cle = reutilisation::cle(d, *z, &choisies, &relief, &travail.join(format!("national/z{z}.bin")))?;
        if let Some(src) = reutilisation::trouver(&cli.tiles, &cli.publication, d, &cle) {
            reutilisation::lier(&src, &partiel)?;
            fs::rename(&partiel, &sortie).ctx(sortie.display())?;
            journal(&format!("{d} : repris de {}, empreinte {}", src.display(), empreinte(&sortie)?));
            return Ok(());
        }
        let mut a: Vec<String> = vec![
            "departement".into(),
            "--gpkg".into(),
            arg(gpkg),
            "--dept".into(),
            orchestre::code_dept(d),
            "--zone".into(),
            z.to_string(),
            "--national".into(),
            arg(&travail.join(format!("national/z{z}.bin"))),
            "--relief".into(),
            arg(&cli.sources.join("derives/relief")),
            "--sortie".into(),
            arg(&partiel),
            "--etiquette".into(),
            d.to_string(),
        ];
        if *z == 0 {
            let p = plan.insee200.as_ref().ctx("carreaux de 200 m absents du manifeste")?;
            a.extend(["--insee200".into(), arg(p)]);
        } else if let Some(f) = orchestre::carreaux_1km(d) {
            let p = insee1k.as_ref().ctx("carreaux de 1 km absents du manifeste")?;
            a.extend(["--insee1k".into(), arg(&p.join(f))]);
        }
        let t = Instant::now();
        executer_commande(&chaine, &a, &journaux.join(format!("{d}.log")), cli.threads)?;
        let f = partiel.join(reutilisation::FICHIER);
        fs::write(&f, format!("{cle}\n")).ctx(f.display())?;
        fs::rename(&partiel, &sortie).ctx(sortie.display())?;
        journal(&format!("{d} : {:.0} s, empreinte {}", t.elapsed().as_secs_f64(), empreinte(&sortie)?));
        Ok(())
    })?;

    // 5 et 6. Contrôle croisé et graphe : repris d'une publication complète
    // de même clé d'ensemble (mêmes départements, même contenu), sinon calculés.
    let empreintes: Vec<(String, String)> = plan
        .departements
        .keys()
        .map(|d| Ok((d.clone(), empreinte(&travail.join("departements").join(d))?)))
        .collect::<Res<_>>()?;
    let cle_ensemble = reutilisation::cle_ensemble(&empreintes);
    let dossiers: Vec<PathBuf> = plan.departements.keys().map(|d| travail.join("departements").join(d)).collect();
    let tirage = Tirage { chaine: &chaine, travail: &travail, journaux: &journaux, dossiers: &dossiers };
    let tous_les_threads = cli.processus * cli.threads;
    if let Some(src) = reutilisation::trouver_ensemble(&cli.tiles, &cli.publication, &cle_ensemble) {
        reutilisation::lier_ensemble(&src, &travail)?;
        journal(&format!("contrôle et graphe : repris de {}", src.display()));
    } else {
        // 5. Contrôle croisé : décodage, doublons, raccords entre départements.
        let mut a = vec!["controle".into()];
        a.extend(dossiers.iter().map(|d| arg(d)));
        executer_commande(&chaine, &a, &journaux.join("controle.log"), cli.threads)
            .map_err(|e| Erreur(format!("contrôle non conforme ({e}) : voir journaux/controle.log")))?;
        journal("contrôle : CONFORME");
    }
    // 6. Graphe routier national, ordre CCH compris : un seul processus, tous les threads.
    let graphe = travail.join("graphe.bin");
    let empreinte_graphe = tirage.fichier("graphe", "graphe.bin", || None, tous_les_threads)?;

    // 6 bis. Structure CCH du graphe, relue par mmap au serveur : reprise d'une
    // publication complète de même graphe, sinon construite (France : ~20 s).
    let fichier_cch = travail.join(cch::FICHIER);
    if !fichier_cch.exists() {
        if let Some(src) = cch::trouver(&cli.tiles, &cli.publication, &empreinte_graphe) {
            fs::hard_link(&src, &fichier_cch).ctx(fichier_cch.display())?;
            journal(&format!("cch : reprise de {}", src.display()));
        } else {
            let a = vec!["cch".into(), "--graphe".into(), arg(&graphe), "--sortie".into(), arg(&fichier_cch)];
            let t = Instant::now();
            executer_commande(&chaine, &a, &journaux.join("cch.log"), tous_les_threads)?;
            journal(&format!("cch : {:.0} s", t.elapsed().as_secs_f64()));
        }
    }
    let empreinte_cch = cch::empreinte(&fichier_cch)?;

    // 7. Index national des tiles (en-têtes) : repris d'une publication de même
    // clé d'ensemble qui l'a, sinon lu (une lecture de 26 octets par tile). Un seul
    // thread : sur les disques de srv, la tête de lecture suit l'ordre des décalages
    // (France à froid : 414 s ; à 2 threads, plus de deux fois plus lent).
    let index = travail.join("index.bin");
    let deja = || reutilisation::trouver_index(&cli.tiles, &cli.publication, &cle_ensemble);
    let empreinte_index = tirage.fichier("index", "index.bin", deja, 1)?;

    // 7 bis. Réseau ferré national : de même, tiré des tiles.
    let deja = || reutilisation::trouver_rails(&cli.tiles, &cli.publication, &cle_ensemble);
    let empreinte_rails = tirage.fichier("rails", rails::FICHIER, deja, tous_les_threads)?;

    // 8. Carte de fond (pyramide) : reprise d'une publication de même clé
    // d'ensemble et de même version de la carte, sinon calculée.
    let carte = travail.join("carte");
    if !carte.join("EMPREINTE").is_file() {
        let version = beta1_datachain::carte::version();
        if let Some(src) = reutilisation::trouver_carte(&cli.tiles, &cli.publication, &cle_ensemble, &version) {
            let _ = fs::remove_dir_all(&carte);
            reutilisation::lier(&src, &carte)?;
            journal(&format!("carte : reprise de {}", src.display()));
        } else {
            let mut a = vec!["carte".into(), "--sortie".into(), arg(&carte)];
            a.extend(dossiers.iter().map(|d| arg(d)));
            let t = Instant::now();
            executer_commande(&chaine, &a, &journaux.join("carte.log"), tous_les_threads)?;
            journal(&format!("carte : {:.0} s", t.elapsed().as_secs_f64()));
        }
    }
    let f = carte.join("EMPREINTE");
    let empreinte_carte = fs::read_to_string(&f).ctx(f.display())?.trim().to_owned();

    // 9. Liste des paquets et masque du monde (client) : quelques secondes,
    // recalculés à chaque publication.
    let paquets = travail.join("paquets.bin");
    let empreinte_paquets = beta1_datachain::paquets::executer(&dossiers, &paquets)?;
    let terres = plan.terres.as_ref().ctx("terres de Natural Earth absentes du manifeste")?;
    let empreinte_monde = beta1_datachain::monde::executer(terres, &travail.join("monde.bin"))?;
    let mut nationaux: Vec<PathBuf> = fs::read_dir(travail.join("national"))
        .ctx("national")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "bin"))
        .collect();
    nationaux.sort();
    let empreinte_lieux = beta1_datachain::lieux::executer(&nationaux, &dossiers, &travail.join("lieux.bin"))?;
    let empreinte_communes = beta1_datachain::communes::executer(&nationaux, &dossiers, &travail.join("communes.bin"))?;
    let empreinte_fragments = beta1_datachain::fragments::executer(&dossiers, &travail.join("fragments.bin"))?;
    journal(&format!(
        "paquets {empreinte_paquets}, monde {empreinte_monde}, lieux {empreinte_lieux}, communes {empreinte_communes}, fragments {empreinte_fragments}"
    ));

    // 9 bis. Marées des tiles côtières de l'index (FES2022), sauf --sans-marees.
    let empreinte_marees = if plan.fes.is_empty() {
        if !cli.sans_marees {
            return Err("FES2022 absent du manifeste (--sans-marees pour publier sans marées)".into());
        }
        None
    } else {
        let sortie = travail.join("marees.bin");
        if !sortie.exists() {
            let mut a = vec!["marees".into(), "--index".into(), arg(&index), "--sortie".into(), arg(&sortie)];
            a.push("--fes".into());
            a.extend(plan.fes.iter().map(|f| arg(f)));
            let t = Instant::now();
            executer_commande(&chaine, &a, &journaux.join("marees.log"), tous_les_threads)?;
            journal(&format!("marées : {:.0} s", t.elapsed().as_secs_f64()));
        }
        let b = fs::read(&sortie).ctx(sortie.display())?;
        Some(blake3::hash(&b).to_hex()[..16].to_string())
    };

    // 10. Manifeste de la publication, marqueur, renommage.
    let mut m = format!("publication {}\nversion {}\n", cli.publication, env!("CARGO_PKG_VERSION"));
    for (d, e) in &empreintes {
        m.push_str(&format!("{d} {e}\n"));
    }
    m.push_str(&format!("graphe {empreinte_graphe}\n"));
    m.push_str(&format!("cch {empreinte_cch}\n"));
    m.push_str(&format!("index {empreinte_index}\n"));
    m.push_str(&format!("rails {empreinte_rails}\nrails-version {}\n", rails::VERSION));
    m.push_str(&format!("carte {empreinte_carte}\n"));
    m.push_str(&format!("paquets {empreinte_paquets}\n"));
    m.push_str(&format!("monde {empreinte_monde}\n"));
    m.push_str(&format!("lieux {empreinte_lieux}\n"));
    m.push_str(&format!("communes {empreinte_communes}\n"));
    m.push_str(&format!("fragments {empreinte_fragments}\n"));
    if let Some(e) = &empreinte_marees {
        m.push_str(&format!("marees {e}\n"));
    }
    fs::write(travail.join("MANIFESTE"), m).ctx("MANIFESTE")?;
    fs::write(travail.join(reutilisation::FICHIER), format!("{cle_ensemble}\n")).ctx("CLE")?;
    fs::write(travail.join("COMPLET"), "").ctx("COMPLET")?;
    fs::rename(&travail, &fin).ctx(fin.display())?;
    nettoyer(cli);
    Ok(())
}

/// Ce qui se tire des tiles de tous les départements : le binaire `chaine`, la publication en cours et ses
/// journaux, les départements.
struct Tirage<'a> {
    chaine: &'a Path,
    travail: &'a Path,
    journaux: &'a Path,
    dossiers: &'a [PathBuf],
}

impl Tirage<'_> {
    /// Le fichier national `nom`, que rend `chaine <commande>` : celui d'un passage précédent, sinon repris de la
    /// publication que trouve `deja`, sinon tiré des tiles. Rend son empreinte.
    fn fichier(
        &self,
        commande: &str,
        nom: &str,
        deja: impl FnOnce() -> Option<PathBuf>,
        threads: usize,
    ) -> Res<String> {
        let sortie = self.travail.join(nom);
        if !sortie.exists() {
            if let Some(src) = deja() {
                fs::hard_link(&src, &sortie).ctx(sortie.display())?;
                journal(&format!("{commande} : repris de {}", src.display()));
            } else {
                let mut a = vec![commande.to_owned(), "--sortie".into(), arg(&sortie)];
                a.extend(self.dossiers.iter().map(|d| arg(d)));
                let t = Instant::now();
                executer_commande(self.chaine, &a, &self.journaux.join(format!("{commande}.log")), threads)?;
                journal(&format!("{commande} : {:.0} s", t.elapsed().as_secs_f64()));
            }
        }
        let b = fs::read(&sortie).ctx(sortie.display())?;
        Ok(blake3::hash(&b).to_hex()[..16].to_string())
    }
}

/// `--adopter` : clés des départements terminés d'une publication existante
/// (complète ou interrompue), calculées avec ses propres références nationales.
fn adopter(cli: &Cli) -> Res<()> {
    let toutes = manifeste::lire(MANIFESTE).map_err(|e| Erreur(e.to_string()))?;
    let choisies: Vec<Source> = toutes
        .into_iter()
        .filter(|s| s.zone == "FRANCE" || cli.zones.is_empty() || cli.zones.contains(&s.zone))
        .collect();
    let plan = orchestre::planifier(&choisies, &cli.sources).map_err(Erreur)?;
    let fin = cli.tiles.join(&cli.publication);
    let racine = if fin.is_dir() { fin } else { cli.tiles.join(format!("{}.partiel", cli.publication)) };
    let relief = cli.sources.join("derives/relief");
    let (mut adoptes, mut deja, mut absents) = (0, 0, 0);
    for (d, (z, _)) in &plan.departements {
        let dossier = racine.join("departements").join(d);
        let f = dossier.join(reutilisation::FICHIER);
        if !dossier.join("controles.txt").is_file() {
            absents += 1;
        } else if f.exists() {
            deja += 1;
        } else {
            let cle = reutilisation::cle(d, *z, &choisies, &relief, &racine.join(format!("national/z{z}.bin")))?;
            fs::write(&f, format!("{cle}\n")).ctx(f.display())?;
            adoptes += 1;
        }
    }
    journal(&format!(
        "{} : {adoptes} départements adoptés, {deja} avaient déjà leur clé, {absents} non terminés",
        racine.display()
    ));
    // Clé d'ensemble : publication complète seulement (contrôle passé, graphe écrit).
    let f = racine.join(reutilisation::FICHIER);
    if absents == 0 && racine.join("COMPLET").is_file() && racine.join("graphe.bin").is_file() && !f.exists() {
        let empreintes: Vec<(String, String)> = plan
            .departements
            .keys()
            .map(|d| Ok((d.clone(), empreinte(&racine.join("departements").join(d))?)))
            .collect::<Res<_>>()?;
        fs::write(&f, format!("{}\n", reutilisation::cle_ensemble(&empreintes))).ctx(f.display())?;
        journal(&format!("{} : contrôle et graphe adoptés", racine.display()));
    }
    Ok(())
}

/// Supprime les anciennes publications ; une erreur est signalée sans faire
/// échouer la publication, déjà complète.
fn nettoyer(cli: &Cli) {
    let b = nettoyage::nettoyer(&cli.tiles, &cli.publication, cli.garder, std::time::SystemTime::now());
    for n in &b.supprimees {
        journal(&format!("ancienne publication supprimée : {n}"));
    }
    for e in &b.erreurs {
        journal(&format!("nettoyage : {e}"));
    }
}

fn arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Binaire voisin de celui-ci (même image, même dossier).
fn binaire(nom: &str) -> Res<PathBuf> {
    let ici = std::env::current_exe().ctx("chemin du binaire")?;
    let b = ici.parent().ctx("dossier du binaire")?.join(nom);
    if b.exists() { Ok(b) } else { Err(format!("{} introuvable", b.display()).into()) }
}

/// Lance `chaine` pour une édition, sauf si son résultat existe, tiré des mêmes sources.
fn lancer(chaine: &Path, a: &[String], e: &Edition, journaux: &Path, threads: usize) -> Res<()> {
    if derives::a_jour(&e.sortie, &e.sources)? {
        return Ok(());
    }
    if let Some(d) = e.sortie.parent() {
        fs::create_dir_all(d).ctx(d.display())?;
    }
    let t = Instant::now();
    executer_commande(chaine, a, &journaux.join(format!("{}.log", e.nom)), threads)?;
    derives::noter(&e.sortie, &e.sources)?;
    journal(&format!("{} : {:.0} s", e.nom, t.elapsed().as_secs_f64()));
    Ok(())
}

fn executer_commande(chaine: &Path, a: &[String], log: &Path, threads: usize) -> Res<()> {
    let f = fs::File::create(log).ctx(log.display())?;
    let f2 = f.try_clone().ctx(log.display())?;
    let s = Command::new(chaine)
        .arg("--threads")
        .arg(threads.to_string())
        .args(a)
        // Sans ces réglages, l'allocateur garde 22 Go au lieu de 7,5 (Manche, P-26).
        .env("MALLOC_MMAP_THRESHOLD_", "262144")
        .env("MALLOC_TRIM_THRESHOLD_", "1048576")
        .env("MALLOC_ARENA_MAX", "8")
        .stdin(Stdio::null())
        .stdout(f)
        .stderr(f2)
        .status()
        .ctx(chaine.display())?;
    if s.success() { Ok(()) } else { Err(format!("{} ({s}), journal {}", a[0], log.display()).into()) }
}

/// Exécute `f` sur chaque élément, `n` à la fois ; la première erreur arrête la suite.
fn parallele<T: Sync>(n: usize, v: &[T], f: impl Fn(&T) -> Res<()> + Sync) -> Res<()> {
    let file = Mutex::new(v.iter());
    let erreur: Mutex<Option<Erreur>> = Mutex::new(None);
    std::thread::scope(|p| {
        for _ in 0..n.max(1) {
            p.spawn(|| {
                loop {
                    if erreur.lock().map_or(true, |e| e.is_some()) {
                        return;
                    }
                    let Some(x) = file.lock().ok().and_then(|mut i| i.next()) else { return };
                    if let Err(e) = f(x)
                        && let Ok(mut g) = erreur.lock()
                    {
                        g.get_or_insert(e);
                    }
                }
            });
        }
    });
    match erreur.into_inner() {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err("verrou empoisonné".into()),
    }
}

/// Extrait les CSV des carreaux de 1 km du zip de l'INSEE, une fois.
fn extraire_insee1k(plan: &Plan, sources: &Path) -> Res<Option<PathBuf>> {
    let Some((z, tirees_de)) = &plan.insee1k else { return Ok(None) };
    let dossier = sources.join("derives/insee");
    let mut besoin: Vec<&str> = Vec::new();
    for f in plan.departements.keys().filter_map(|d| orchestre::carreaux_1km(d)) {
        if !derives::a_jour(&dossier.join(f), tirees_de)? {
            besoin.push(f);
        }
    }
    if besoin.is_empty() {
        return Ok(Some(dossier));
    }
    fs::create_dir_all(&dossier).ctx(dossier.display())?;
    let mut a = zip::ZipArchive::new(fs::File::open(z).ctx(z.display())?).ctx(z.display())?;
    for f in besoin {
        let mut e = a.by_name(f).ctx(format!("{} : {f}", z.display()))?;
        let partiel = dossier.join(format!("{f}.partiel"));
        let mut o = fs::File::create(&partiel).ctx(partiel.display())?;
        std::io::copy(&mut e, &mut o).ctx(partiel.display())?;
        fs::rename(&partiel, dossier.join(f)).ctx(f)?;
        derives::noter(&dossier.join(f), tirees_de)?;
    }
    Ok(Some(dossier))
}

fn empreinte(dossier: &Path) -> Res<String> {
    let c = fs::read_to_string(dossier.join("controles.txt")).ctx(dossier.display())?;
    c.lines()
        .find_map(|l| l.strip_prefix("empreinte ").map(str::to_owned))
        .ctx(format!("{} : pas d'empreinte", dossier.display()))
}
