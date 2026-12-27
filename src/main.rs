mod disk;
mod probe;

use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "\
Usage: memorychecker                     list drives
       memorychecker <disk> [iterations] [--replug]
                                         test a drive (ERASES it)
iterations: how many random blocks to test, 2000 if not given; more takes longer and narrows
          the result
--replug: before checking, wait for you to unplug the drive and plug it back in, which also
          proves that the data survives without power
Exit code: 0 genuine, 1 fake or failing, 2 could not test";

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

fn verdict(r: &probe::Report, size: u64) -> String {
    let kept = format!("{} of {} random blocks kept their data", r.good_samples, r.samples);
    let range = format!("{} to {} (95% confidence)", gb(r.low), gb(r.high));
    if let Some(real) = r.wrap {
        format!("FAKE. Real size: {} ({real} bytes), after which addresses start over.", gb(real))
    } else if r.aliased {
        format!("FAKE. Different addresses share the same storage. Real size: at most {}.", gb(r.high))
    } else if r.genuine {
        format!("GENUINE. {kept}, so at least {} is real (95% confidence).", gb(r.low))
    } else {
        let estimate = gb((size as f64 * r.good_samples as f64 / r.samples as f64) as u64);
        let edge = r.edge.map_or("Bad blocks are mixed with good ones: this may be a failing drive.".into(), |(good, bad)| {
            format!("Everything up to {} worked and everything from {} on failed.", gb(good), gb(bad))
        });
        format!("FAKE OR FAILING. {kept}.\nEstimated real size: {estimate}, range {range}.\n{edge}")
    }
}

fn progress(stage: &str) -> impl FnMut(usize, usize) {
    let mut shown = None;
    move |done, total| {
        let percent = done * 100 / total;
        if shown != Some(percent) {
            eprint!("\r{stage}: {percent}%   ");
            shown = Some(percent);
        }
    }
}

/// Ok(true) unless a tested drive turned out fake.
fn cli() -> io::Result<bool> {
    let (flags, args): (Vec<String>, Vec<String>) = std::env::args().skip(1).partition(|a| a == "--replug");
    let numbers: Option<Vec<u32>> = args.iter().map(|a| a.parse().ok()).collect();
    let (number, iterations) = match numbers.as_deref() {
        Some([]) => {
            for d in disk::list() {
                let note = if d.external { "" } else { "  (internal, cannot be tested)" };
                println!("Disk {}: {}, {}{note}", d.number, d.model, gb(d.size));
            }
            println!("\n{USAGE}");
            return Ok(true);
        }
        Some(&[number]) => (number, probe::Params::default().samples),
        Some(&[number, iterations]) if iterations > 0 => (number, iterations.into()),
        _ => return Err(io::Error::other(USAGE)),
    };

    let mut disk = disk::RawDisk::open(number).map_err(|e| match e.kind() {
        ErrorKind::PermissionDenied => io::Error::other("run this from a terminal opened as administrator"),
        ErrorKind::NotFound => io::Error::other(format!("there is no disk {number}")),
        _ => e,
    })?;
    let info = disk.info()?;
    println!("Disk {number}: {}, claims {}", info.model, gb(info.size));
    for line in disk::contents(number) {
        println!("  {line}");
    }
    let params = probe::Params { samples: iterations, ..Default::default() };
    let (bytes, share) = probe::cost(info.size, &params);
    println!("{iterations} iterations: writes about {}, proves up to {:.2}% of the drive real", gb(bytes), share * 100.0);
    println!("This destroys the data on this drive. Type ERASE {number} to continue:");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim() != format!("ERASE {number}") {
        return Err(io::Error::other("cancelled, nothing was written"));
    }
    // Disk numbers are reused, and a card reader can get another card while we wait.
    if disk.info()? != info {
        return Err(io::Error::other("the drive changed, nothing was written"));
    }
    disk.clear_partitions()?;

    let seed = RandomState::new().hash_one(0);
    let started = Instant::now();
    let plan = probe::write(&mut disk, &params, seed, progress("Writing"))?;
    if !flags.is_empty() {
        drop(disk);
        println!("\rUnplug the drive, wait 10 seconds, and plug it back in. Do not format it.");
        disk = disk::wait_for_replug(&info)?;
    }
    let report = probe::check(&mut disk, &params, seed, &plan, progress("Checking"))?;
    eprint!("\r                    \r");
    println!("{}\nTook {:.0?}. Create a new partition in Disk Management before using the drive again.", verdict(&report, info.size), started.elapsed());
    Ok(report.genuine)
}

fn main() -> ExitCode {
    match cli() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
