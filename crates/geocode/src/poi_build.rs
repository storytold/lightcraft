//! Build the places file (`places.lcpoi`, [`crate::poi`]) the Map view's search reads, from the GeoNames dump
//! (CC-BY 4.0, "GeoNames, geonames.org"): towns of 1 000 people or more, every capital, and sights (peaks, museums,
//! beaches, castles, parks…) of the whole world.
//!
//! The user downloads `allCountries.zip` (about 400 MB) from <https://download.geonames.org/export/dump/> and unzips
//! it by hand into a folder (the text file is about 1.5 GB), with `admin1CodesASCII.txt` and `countryInfo.txt`. This
//! reads that folder, line by line: nothing is downloaded or unpacked here (`craft-zip` reads whole archives in
//! memory). Run it with `lightcraft-cli places build` or from Settings ▸ Map ▸ Place names.
//!
//! Sources: GeoNames dump readme (columns, feature codes; prose); own design.

use std::io::BufRead;
use std::path::Path;

use crate::poi::{PoiIn, build};
use crate::{GeoNames, LatLon};

/// Sights kept: GeoNames feature code → kind byte (1 peak, 2 museum, 3 beach, 4 other sight, 5 area (park, reserve, glacier, mountain range), as
/// `lightcraft_engine`'s `map.search` names them) and the score it starts from.
/// shortcut: a fixed score per kind, no Wikipedia or visitor data (GeoNames has none); rank peaks by height
/// and the rest alike; add a popularity source if search order disappoints.
const SIGHTS: &[(&str, u8, u32)] = &[
    ("MT", 1, 0),
    ("MTS", 5, 20_000),
    ("PK", 1, 0),
    ("PKS", 1, 0),
    ("VLC", 1, 0),
    ("PASS", 1, 0),
    ("MUS", 2, 50_000),
    ("BCH", 3, 20_000),
    ("BCHS", 3, 20_000),
    ("FLLS", 4, 15_000),
    ("GLCR", 5, 15_000),
    ("CAVE", 4, 10_000),
    ("CSTL", 4, 30_000),
    ("PAL", 4, 30_000),
    ("MNMT", 4, 30_000),
    ("RUIN", 4, 20_000),
    ("ANS", 4, 20_000),
    ("PYR", 4, 30_000),
    ("PYRS", 4, 30_000),
    ("TMPL", 4, 10_000),
    ("LTHSE", 4, 10_000),
    ("PRK", 5, 20_000),
    ("RSV", 5, 10_000),
    ("ZOO", 4, 20_000),
    ("GDN", 4, 10_000),
    ("HSTS", 4, 10_000),
];

/// Town feature codes left out: abandoned, destroyed, historical populated places and sections of one.
const NOT_TOWNS: &[&str] = &["PPLQ", "PPLW", "PPLH", "PPLX", "PPLCH"];

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Smallest population of a town kept (capitals are always kept).
    pub min_pop: u64,
    /// Other spellings kept per place, besides the ASCII name.
    pub aliases: usize,
}

/// Counts for the report.
#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    pub towns: usize,
    pub sights: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options { min_pop: 1000, aliases: 4 }
    }
}

/// The dump files a build reads, in the folder the user unzipped them to.
pub const DUMP_FILES: [&str; 3] = ["allCountries.txt", "admin1CodesASCII.txt", "countryInfo.txt"];

/// The places of a dump as an extract file's bytes. Bad lines are skipped. `progress` is given the bytes read so far and
/// says whether to go on (false stops with an error).
pub fn extract(
    all: impl BufRead,
    admin1: &str,
    countries: &str,
    o: &Options,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<(Vec<u8>, Counts), String> {
    struct Row {
        name: String,
        aliases: Vec<String>,
        at: LatLon,
        iso: String,
        admin1: String,
        kind: u8,
        score: u32,
    }
    let mut rows = Vec::new();
    // the lines of the towns, by country: a sight is named by the nearest town of its own country
    let mut towns_text: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut counts = Counts::default();
    let mut all = all;
    let mut buf = Vec::new();
    let (mut read, mut lines) = (0u64, 0u32);
    loop {
        buf.clear();
        let n = all.read_until(b'\n', &mut buf).map_err(|e| format!("reading the dump: {e}"))?;
        if n == 0 {
            break;
        }
        read += n as u64;
        lines = lines.wrapping_add(1);
        if lines % 16_384 == 0 && !progress(read) {
            return Err("stopped".into());
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        let f: Vec<&str> = line.splitn(20, '\t').collect();
        // 1 name, 2 ASCII name, 3 other names, 4 lat, 5 lon, 6 class, 7 code, 8 country, 14 population, 15 elevation, 16 DEM
        let (Some(name), Some(lat), Some(lon), Some(code), Some(iso)) = (f.get(1), f.get(4), f.get(5), f.get(7), f.get(8)) else { continue };
        let (Ok(lat), Ok(lon)) = (lat.trim().parse::<f64>(), lon.trim().parse::<f64>()) else { continue };
        let at = LatLon::new(lat, lon);
        if !at.is_valid() || name.trim().is_empty() {
            continue;
        }
        let pop = f.get(14).and_then(|p| p.trim().parse::<u64>().ok()).unwrap_or(0);
        let town = f.get(6) == Some(&"P") && !NOT_TOWNS.contains(code) && (pop >= o.min_pop || *code == "PPLC" || *code == "PPLCD");
        let sight = SIGHTS.iter().find(|(c, ..)| c == code);
        let (kind, score) = if town {
            (0, u32::try_from(pop).unwrap_or(u32::MAX))
        } else if let Some((_, kind, base)) = sight {
            // a peak ranks by its height, in metres (0 when unknown)
            let metres = f.get(15).into_iter().chain(f.get(16)).find_map(|e| e.trim().parse::<i64>().ok()).unwrap_or(0).clamp(0, 9000);
            (*kind, if *kind == 1 { 1_000 + u32::try_from(metres).unwrap_or(0) * 100 } else { *base })
        } else {
            continue;
        };
        if town {
            counts.towns += 1;
            // GeoNames::parse reads the same columns: it finds a sight's nearest town (City, State, Country)
            let text = towns_text.entry(iso.trim().to_string()).or_default();
            text.push_str(line);
            text.push('\n');
        } else {
            counts.sights += 1;
        }
        // the ASCII spelling is always kept (it is what makes `montreal` find Montréal); the quota is for other names
        let mut aliases: Vec<String> = Vec::new();
        let ascii = f.get(2).map_or("", |a| a.trim());
        if !ascii.is_empty() && ascii != name.trim() {
            aliases.push(ascii.to_string());
        }
        let mut left = o.aliases;
        for a in f.get(3).into_iter().flat_map(|l| l.split(',')) {
            let a = a.trim();
            if left == 0 || a.is_empty() || a.chars().count() > 60 || a == name.trim() || aliases.iter().any(|x| x == a) {
                continue;
            }
            aliases.push(a.to_string());
            left -= 1;
        }
        rows.push(Row {
            name: name.trim().to_string(),
            aliases,
            at,
            iso: iso.trim().to_string(),
            admin1: f.get(10).map_or_else(String::new, |a| a.trim().to_string()),
            kind,
            score,
        });
    }
    if !progress(read) {
        return Err("stopped".into());
    }
    // the nearest town (within 50 km) names the City, State and Country of a sight
    let g: std::collections::HashMap<String, GeoNames> =
        towns_text.into_iter().map(|(iso, text)| (iso, GeoNames::parse(&text, Some(admin1), Some(countries)))).collect();
    // a sight's own State: its admin1 code (GeoNames column 11), "FR.11" in admin1CodesASCII.txt
    let admin1_names: std::collections::HashMap<&str, &str> = admin1
        .lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            Some((*c.first()?, *c.get(1)?))
        })
        .collect();
    // a sight with no town of its country near it still gets its country's name (countryInfo.txt: ISO in column 0, name in 4)
    let country_names: std::collections::HashMap<&str, &str> = countries
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            Some((*c.first()?, *c.get(4)?))
        })
        .collect();
    let places: Vec<PoiIn> = rows
        .into_iter()
        .map(|r| {
            // only a town of the sight's own country names it: its State and Country stay consistent with `iso`
            let near = g.get(&r.iso).and_then(|g| g.reverse(r.at)).unwrap_or_default();
            let city = if r.kind == 0 { r.name.clone() } else { near.city };
            let country = if !near.country.is_empty() {
                near.country
            } else {
                country_names.get(r.iso.as_str()).map_or_else(|| r.iso.clone(), |n| (*n).to_string())
            };
            PoiIn {
                name: r.name,
                city,
                // its own admin1 region when the dump names one, else its nearest town's
                state: admin1_names.get(format!("{}.{}", r.iso, r.admin1).as_str()).map_or(near.state, |s| (*s).to_string()),
                country,
                iso: r.iso,
                lat: r.at.lat,
                lon: r.at.lon,
                kind: r.kind,
                score: r.score,
                aliases: r.aliases,
            }
        })
        .collect();
    if !progress(read) {
        return Err("stopped".into());
    }
    let bytes = build(&places).map_err(|e| e.to_string())?;
    Ok((bytes, counts))
}

/// A dump file opened without waiting for a writer (a pipe left in its place would block), and only if it is a regular file.
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

fn read(dir: &Path, name: &str) -> Result<String, String> {
    open_regular(&dir.join(name)).and_then(|mut f| std::io::read_to_string(&mut f)).map_err(|e| {
        format!("{}: {e}. Download the dump from https://download.geonames.org/export/dump/ and unzip it into this folder", dir.join(name).display())
    })
}

/// Build the places file from the dump files in `input` ([`DUMP_FILES`]) and write it to `out` (a temporary file
/// renamed over it, so a failed build leaves the old file). `progress` gets (bytes read, bytes in the dump) and says
/// whether to go on.
pub fn build_dir(input: &Path, out: &Path, o: &Options, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(Counts, u64), String> {
    let (admin1, countries) = (read(input, DUMP_FILES[1])?, read(input, DUMP_FILES[2])?);
    let path = input.join(DUMP_FILES[0]);
    let all = open_regular(&path).map_err(|e| format!("{}: {e}. Unzip allCountries.zip into this folder", path.display()))?;
    let total = all.metadata().map(|m| m.len()).unwrap_or(0);
    let (bytes, counts) = extract(std::io::BufReader::new(all), &admin1, &countries, o, &mut |done| progress(done, total))?;
    if bytes.len() as u64 > crate::poi::MAX_FILE_BYTES {
        return Err("the places file would be too large to load: build with fewer other spellings (--aliases) or a higher --min-pop".into());
    }
    if counts.towns + counts.sights == 0 {
        return Err("the dump holds no usable places (is allCountries.txt the whole GeoNames file?)".into());
    }
    if !progress(total, total) {
        return Err("stopped".into());
    }
    // a temporary file of its own, created new (never through a link left at a fixed name), then renamed over `out`
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = out.with_extension(format!("lcpoi.{}.{stamp}.tmp", std::process::id()));
    // removed only once this build has created it: a name that already exists is not ours to delete
    let mut f = std::fs::File::create_new(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Err(e) = std::io::Write::write_all(&mut f, &bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", tmp.display()));
    }
    drop(f);
    // a stop during the write leaves the old file in place
    if !progress(total, total) {
        let _ = std::fs::remove_file(&tmp);
        return Err("stopped".into());
    }
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", out.display())
    })?;
    Ok((counts, bytes.len() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::poi::PoiIndex;

    /// One dump line from its columns: name, ASCII name, other names, lat, lon, class, code, country, population, elevation.
    fn row(c: [&str; 10]) -> String {
        let [name, ascii, alt, lat, lon, class, code, cc, pop, elev] = c;
        format!("1\t{name}\t{ascii}\t{alt}\t{lat}\t{lon}\t{class}\t{code}\t{cc}\t\t11\t\t\t\t{pop}\t{elev}\t\tEurope/Paris\t2024-01-01\n")
    }

    #[test]
    fn towns_and_sights_are_found_with_their_town_state_and_country() {
        let dump = [
            row(["Paris", "Paris", "Lutetia,Parigi", "48.85", "2.35", "P", "PPLC", "FR", "2138551", ""]),
            row(["Musée du Louvre", "Musee du Louvre", "", "48.8611", "2.3380", "S", "MUS", "FR", "0", ""]),
            row(["Mont Blanc", "Mont Blanc", "", "45.83", "6.86", "T", "MT", "FR", "0", "4807"]),
            row(["Ghost Town", "Ghost Town", "", "45.0", "6.0", "P", "PPLQ", "FR", "5000", ""]),
            row(["Parc des Ecrins", "Parc des Ecrins", "", "44.9", "6.3", "L", "PRK", "FR", "0", ""]),
            row(["Hamlet", "Hamlet", "", "45.1", "6.1", "P", "PPL", "FR", "12", ""]),
            row(["A field", "A field", "", "45.2", "6.2", "L", "AREA", "FR", "0", ""]),
            "bad line\n".into(),
        ]
        .concat();
        let (bytes, counts) =
            extract(dump.as_bytes(), "FR.11\tÎle-de-France\n", "#c\nFR\tFRA\t250\tFR\tFrance\n", &Options::default(), &mut |_| true).unwrap();
        assert_eq!(counts, Counts { towns: 1, sights: 3 }, "an abandoned town, a hamlet, a field and a bad line are left out");
        let i = PoiIndex::from_bytes(bytes).unwrap();
        let louvre = &i.search("musee", 5)[0];
        assert_eq!(
            (louvre.name.as_str(), louvre.city.as_str(), louvre.state.as_str(), louvre.country.as_str(), louvre.kind),
            ("Musée du Louvre", "Paris", "Île-de-France", "France", 2)
        );
        assert_eq!(i.search("parigi", 5)[0].name, "Paris", "another spelling finds it");
        assert_eq!(i.search("parc", 5)[0].kind, 5, "a park is an area, not a point");
        // far from any town: the country stays the ISO code, no City
        let peak = &i.search("mont", 5)[0];
        assert_eq!((peak.kind, peak.city.as_str(), peak.country.as_str()), (1, "", "France"), "far from a town: its country's name, no City");
        assert!(peak.score > 1_000);
    }

    /// The ASCII spelling stays with no other names; a sight does not borrow a town of another country; a dump with
    /// nothing usable is refused and leaves the old file; a stop leaves it too.
    #[test]
    fn spellings_countries_empty_dumps_and_stops() {
        let dump = [
            row(["Paris", "Paris", "", "48.85", "2.35", "P", "PPLC", "FR", "2138551", ""]),
            row(["Schloss Kehl", "Schloss Kehl", "Chateau de Kehl", "48.87", "2.36", "S", "CSTL", "DE", "0", ""]),
            row(["Musée du Louvre", "Musee du Louvre", "Joconde", "48.8611", "2.3380", "S", "MUS", "FR", "0", ""]),
        ]
        .concat();
        let o = Options { min_pop: 1000, aliases: 0 };
        let (bytes, _) =
            extract(dump.as_bytes(), "FR.11\tÎle-de-France\n", "FR\tFRA\t250\tFR\tFrance\nDE\tDEU\t276\tDE\tGermany\n", &o, &mut |_| true).unwrap();
        let i = PoiIndex::from_bytes(bytes).unwrap();
        assert_eq!(i.search("musee", 5)[0].name, "Musée du Louvre", "the ASCII spelling is kept with --aliases 0");
        assert!(i.search("joconde", 5).is_empty(), "an alias is not kept with --aliases 0");
        let o = Options { min_pop: 1000, aliases: 3 };
        let (bytes, _) =
            extract(dump.as_bytes(), "FR.11\tÎle-de-France\n", "FR\tFRA\t250\tFR\tFrance\nDE\tDEU\t276\tDE\tGermany\n", &o, &mut |_| true).unwrap();
        let with = PoiIndex::from_bytes(bytes).unwrap();
        assert_eq!(with.search("joconde", 5)[0].name, "Musée du Louvre", "the same alias finds the museum when aliases are kept");
        let castle = &i.search("schloss", 5)[0];
        assert_eq!((castle.city.as_str(), castle.state.as_str()), ("", ""), "a castle in DE takes no town of FR");
        // a dump with nothing usable, and a stop, leave the old file as it was
        let dir = std::env::temp_dir().join(format!("lightcraft-poi-build-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("admin1CodesASCII.txt"), "").unwrap();
        std::fs::write(dir.join("countryInfo.txt"), "").unwrap();
        std::fs::write(dir.join("allCountries.txt"), "bad line\n").unwrap();
        let out = dir.join("places.lcpoi");
        std::fs::write(&out, b"old").unwrap();
        assert!(build_dir(&dir, &out, &o, &mut |_, _| true).is_err(), "nothing usable");
        std::fs::write(dir.join("allCountries.txt"), &dump).unwrap();
        assert!(build_dir(&dir, &out, &o, &mut |_, _| false).is_err(), "stopped");
        assert_eq!(std::fs::read(&out).unwrap(), b"old", "the old file is kept");
        assert!(build_dir(&dir, &out, &o, &mut |_, _| true).is_ok());
        assert_ne!(std::fs::read(&out).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
