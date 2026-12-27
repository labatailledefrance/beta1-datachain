//! `chaine` : production des tiles, portée de P-26.
//!
//! ```text
//! chaine extraire --source BDTOPO….7z --sortie D029.gpkg
//! chaine relief --source RGEALTI….7z[.001] --sortie z0_1m_D029.rel
//! chaine national --source D029.gpkg … --sortie national-z0.bin
//! chaine departement --gpkg D029.gpkg --dept 29 --zone 0 --national … --relief … --sortie …
//! chaine controle DOSSIER…
//! chaine graphe --sortie graphe.bin DOSSIER…
//! chaine cch --graphe graphe.bin --sortie cch.bin
//! chaine rails --sortie rails.bin DOSSIER…
//! chaine index --sortie index.bin DOSSIER…
//! chaine carte --sortie carte DOSSIER…
//! chaine paquets --sortie paquets.bin DOSSIER…
//! chaine monde --source ne_10m_land.shp --sortie monde.bin
//! chaine lieux --sortie lieux.bin --national z0.bin… DOSSIER…
//! chaine communes --sortie communes.bin --national z0.bin … DOSSIER…
//! chaine fragments --sortie fragments.bin DOSSIER…
//! chaine marees --fes FES2022B_OCEAN_TIDE_EXTRAPOLATED/ --index index.bin --sortie marees.bin
//! chaine annuaire --marees marees.bin --tile x146_y6838 --de 2026-12-03 --jours 3
//! chaine verifier-relief PAQUET…
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use beta1_datachain::erreur::{Contexte, Res};
use beta1_datachain::geo::TileId;
use beta1_datachain::{
    carte, cch, chaine, communes, controle, depot, fragments, graphe, index, lieux, marees, meteo, monde, national,
    paquets, rails, relief,
};
use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "Chaîne de production des tiles de La Bataille de France")]
struct Cli {
    /// Threads (0 : tous les cœurs).
    #[arg(long, global = true, default_value_t = 0)]
    threads: usize,
    #[command(subcommand)]
    commande: Commande,
}

#[derive(Subcommand)]
enum Commande {
    /// Archive 7z de la BD TOPO → GeoPackage.
    Extraire {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        sortie: PathBuf,
    },
    /// Archive(s) du RGE ALTI → paquet de relief.
    Relief {
        #[arg(long, num_args = 1..)]
        source: Vec<PathBuf>,
        #[arg(long)]
        sortie: PathBuf,
        /// Ne garder que les dalles qui touchent cette boîte (km : x0,y0,x1,y1).
        #[arg(long, value_delimiter = ',')]
        boite: Option<Vec<i64>>,
    },
    /// GeoPackages d'une zone → communes et traits de côte de référence.
    National {
        #[arg(long, num_args = 1..)]
        source: Vec<PathBuf>,
        #[arg(long)]
        sortie: PathBuf,
    },
    /// Un département → paquets de tiles.
    Departement(Departement),
    /// Contrôle des tiles écrites (un ou plusieurs départements).
    Controle { dossiers: Vec<PathBuf> },
    /// Départements produits → graphe routier national (ordre CCH compris).
    Graphe {
        #[arg(long)]
        sortie: PathBuf,
        dossiers: Vec<PathBuf>,
    },
    /// Départements produits → réseau ferré national.
    Rails {
        #[arg(long)]
        sortie: PathBuf,
        dossiers: Vec<PathBuf>,
    },
    /// Graphe routier → structure CCH (`CCH_STRC`, relue par mmap au serveur).
    Cch {
        #[arg(long)]
        graphe: PathBuf,
        #[arg(long)]
        sortie: PathBuf,
    },
    /// Départements produits → index national des tiles (en-têtes : drapeaux, bâti, habitants).
    Index {
        #[arg(long)]
        sortie: PathBuf,
        dossiers: Vec<PathBuf>,
    },
    /// Départements produits → pyramide de la carte de fond (dossier `carte`).
    Carte {
        #[arg(long)]
        sortie: PathBuf,
        dossiers: Vec<PathBuf>,
    },
    /// Départements produits → liste des paquets de chaque département (client).
    Paquets {
        #[arg(long)]
        sortie: PathBuf,
        dossiers: Vec<PathBuf>,
    },
    /// Départements produits (et liste écrite à la main) → lieux d'intérêt de la carte (client).
    Lieux {
        #[arg(long)]
        sortie: PathBuf,
        /// Références nationales `z<zone>.bin` (une par zone).
        #[arg(long, required = true)]
        national: Vec<PathBuf>,
        dossiers: Vec<PathBuf>,
    },
    /// Références nationales et départements produits → communes du jeu
    /// (voisines, mairies, régions électriques, zones d'eau).
    Communes {
        #[arg(long)]
        sortie: PathBuf,
        /// Références nationales `z<zone>.bin` (une par zone).
        #[arg(long, required = true)]
        national: Vec<PathBuf>,
        dossiers: Vec<PathBuf>,
    },
    /// Départements produits → communes et habitants de chaque tile (serveur, vue contrôle).
    Fragments {
        #[arg(long)]
        sortie: PathBuf,
        dossiers: Vec<PathBuf>,
    },
    /// Terres de Natural Earth (shapefile) → masque du monde (globe du client).
    Monde {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        sortie: PathBuf,
    },
    /// Prévisions AROME et ARPEGE de Météo-France (dernier run publié) → `<sortie>/meteo.bin` (A-11).
    Meteo {
        #[arg(long)]
        sortie: PathBuf,
        /// Téléchargements simultanés.
        #[arg(long, default_value_t = 8)]
        connexions: usize,
        /// Dernière échéance gardée (heures, 48 au plus ; moins pour un essai).
        #[arg(long, default_value_t = 48)]
        heures: u32,
    },
    /// Constantes de FES2022 (fichiers `<onde>_fes2022.nc` ou `.nc.xz`) →
    /// marées des tiles côtières de l'index (A-11, G-02).
    Marees {
        /// Fichiers de FES2022, ou dossiers qui les contiennent (toute profondeur).
        #[arg(long, num_args = 1..)]
        fes: Vec<PathBuf>,
        #[arg(long)]
        index: PathBuf,
        #[arg(long)]
        sortie: PathBuf,
    },
    /// Pleines et basses mers d'une tile (heures UTC), pour comparer à un annuaire.
    Annuaire {
        #[arg(long)]
        marees: PathBuf,
        /// Tile (« x146_y6838 »).
        #[arg(long)]
        tile: String,
        /// Zone de projection de la tile.
        #[arg(long, default_value_t = 0)]
        zone: u8,
        /// Premier jour (AAAA-MM-JJ, UTC).
        #[arg(long)]
        de: String,
        #[arg(long, default_value_t = 1)]
        jours: u32,
    },
    /// Décode toutes les dalles de paquets de relief.
    VerifierRelief { paquets: Vec<PathBuf> },
}

#[derive(Args)]
struct Departement {
    #[arg(long)]
    gpkg: PathBuf,
    /// Code du département sans zéro de tête (29, 2A, 974).
    #[arg(long)]
    dept: String,
    /// Zone de projection (0 Lambert-93, 1 UTM20, 2 UTM22, 3 UTM40S, 4 UTM38S, 5 UTM21).
    #[arg(long, default_value_t = 0)]
    zone: u8,
    /// Dossier des paquets de relief.
    #[arg(long)]
    relief: Option<PathBuf>,
    /// Référence nationale de la zone (communes, côtes).
    #[arg(long)]
    national: Option<PathBuf>,
    #[arg(long)]
    sortie: PathBuf,
    /// Carreaux de 200 m de l'INSEE (Parquet, métropole).
    #[arg(long)]
    insee200: Option<PathBuf>,
    /// Carreaux de 1 km de l'INSEE (CSV, Martinique et La Réunion).
    #[arg(long)]
    insee1k: Option<PathBuf>,
    /// Pas de quantification du relief (cm).
    #[arg(long, default_value_t = 10)]
    relief_q: i32,
    /// Niveau de compression zstd.
    #[arg(long, default_value_t = 9)]
    niveau: i32,
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    murs: bool,
    /// Taille minimale d'une cour fermée à percer (cases de 2 m).
    #[arg(long, default_value_t = 4)]
    cour_min: u32,
    /// Longueur maximale d'un passage (cases de 2 m).
    #[arg(long, default_value_t = 30)]
    passage_max: u32,
    /// Tiles à traiter seules (« x146_y6838,… »), pour les essais.
    #[arg(long, value_delimiter = ',')]
    essai: Vec<String>,
    /// Bande de mer gardée autour des côtes (km).
    #[arg(long, default_value_t = 30.0)]
    mer_km: f64,
    #[arg(long, default_value = "")]
    etiquette: String,
}

fn tile_de(s: &str) -> Res<TileId> {
    let s = s.trim();
    let (a, b) =
        s.trim_start_matches('x').split_once("_y").ok_or_else(|| format!("tile « {s} » : format x146_y6838"))?;
    let ix = a.parse().map_err(|_| format!("tile « {s} » : ix"))?;
    let iy = b.parse().map_err(|_| format!("tile « {s} » : iy"))?;
    Ok(TileId { ix, iy })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match executer(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("erreur : {e}");
            ExitCode::from(2)
        }
    }
}

fn executer(cli: Cli) -> Res<ExitCode> {
    if cli.threads > 0 {
        rayon::ThreadPoolBuilder::new().num_threads(cli.threads).build_global().ctx("threads")?;
    }
    match cli.commande {
        Commande::Extraire { source, sortie } => relief::extraire_gpkg(&source, &sortie)?,
        Commande::Relief { source, sortie, boite } => {
            let boite = match boite.as_deref() {
                None => None,
                Some(&[x0, y0, x1, y1]) => Some([x0 * 1000, y0 * 1000, x1 * 1000, y1 * 1000]),
                Some(_) => return Err("--boite : quatre valeurs x0,y0,x1,y1 (km)".into()),
            };
            depot::empaqueter(&source, &sortie, boite)?
        }
        Commande::National { source, sortie } => national::construire(&source, &sortie)?,
        Commande::Departement(d) => {
            let essai = d.essai.iter().map(|s| tile_de(s)).collect::<Result<Vec<_>, _>>()?;
            chaine::executer(&chaine::Params {
                gpkg: d.gpkg,
                dept: d.dept,
                sortie: d.sortie,
                zone: d.zone,
                relief: d.relief,
                national: d.national,
                insee200: d.insee200,
                insee1k: d.insee1k,
                relief_q: d.relief_q,
                niveau: d.niveau,
                murs: d.murs,
                cour_min: d.cour_min,
                passage_max: d.passage_max,
                essai,
                mer_km: d.mer_km,
                etiquette: d.etiquette,
            })?;
        }
        Commande::Controle { dossiers } => {
            return Ok(if controle::executer(&dossiers)? == 0 { ExitCode::SUCCESS } else { ExitCode::from(1) });
        }
        Commande::Graphe { sortie, dossiers } => {
            println!("empreinte {}", graphe::executer(&dossiers, &sortie)?);
        }
        Commande::Rails { sortie, dossiers } => {
            println!("empreinte {}", rails::executer(&dossiers, &sortie)?);
        }
        Commande::Cch { graphe, sortie } => {
            println!("empreinte {}", cch::executer(&graphe, &sortie)?);
        }
        Commande::Index { sortie, dossiers } => {
            println!("empreinte {}", index::executer(&dossiers, &sortie)?);
        }
        Commande::Carte { sortie, dossiers } => {
            println!("empreinte {}", carte::executer(&dossiers, &sortie)?);
        }
        Commande::Paquets { sortie, dossiers } => {
            println!("empreinte {}", paquets::executer(&dossiers, &sortie)?);
        }
        Commande::Lieux { sortie, national, dossiers } => {
            println!("empreinte {}", lieux::executer(&national, &dossiers, &sortie)?);
        }
        Commande::Communes { sortie, national, dossiers } => {
            println!("empreinte {}", communes::executer(&national, &dossiers, &sortie)?);
        }
        Commande::Fragments { sortie, dossiers } => {
            println!("empreinte {}", fragments::executer(&dossiers, &sortie)?);
        }
        Commande::Monde { source, sortie } => {
            println!("empreinte {}", monde::executer(&source, &sortie)?);
        }
        Commande::Meteo { sortie, connexions, heures } => {
            let (run, nouveau) = meteo::executer(&sortie, connexions, heures)?;
            println!("run {}{}", meteo::iso(run), if nouveau { "" } else { " (déjà là)" });
        }
        Commande::Marees { fes, index, sortie } => {
            println!("empreinte {}", marees::executer(&fes, &index, &sortie)?);
        }
        Commande::Annuaire { marees: f, tile, zone, de, jours } => {
            let t = tile_de(&tile)?;
            let t = beta1_common::geo::TileId::from_zone(zone, t.ix, t.iy).ctx(format!("zone {zone} inconnue"))?;
            let b = std::fs::read(&f).ctx(f.display())?;
            let m =
                beta1_common::marees::Marees::decode(&b).map_err(|_| format!("{} : fichier invalide", f.display()))?;
            let c = m.constantes(t).ctx(format!("{tile} : pas de marée sur cette tile"))?;
            println!(
                "{tile} : niveau moyen {:.2} m, plus haute mer {:+.2} m, plus basse {:+.2} m",
                f64::from(c.niveau_moyen) / 100.0,
                f64::from(c.plus_haute) / 100.0,
                f64::from(c.plus_basse) / 100.0
            );
            let d0 = marees::jour(&de).ctx(format!("--de {de} : AAAA-MM-JJ attendu"))?;
            for (h, z, pleine) in m.extremes(t, d0, d0 + i64::from(jours) * 86_400_000) {
                println!("{} {} {z:+.2} m", meteo::iso(h), if pleine { "PM" } else { "BM" });
            }
        }
        Commande::VerifierRelief { paquets } => {
            let mut mal = 0;
            for f in &paquets {
                let (n, faux) = depot::verifier(f)?;
                println!("{} : {n} dalles, {faux} fausses", f.display());
                mal += faux;
            }
            return Ok(if mal == 0 { ExitCode::SUCCESS } else { ExitCode::from(1) });
        }
    }
    Ok(ExitCode::SUCCESS)
}
