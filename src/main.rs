use std::io;
use std::process::ExitCode;
use std::time::Instant;

use memorychecker::disk::{self, RawDisk};
use memorychecker::probe::{self, Params};
use memorychecker::{Step, gb};

const USAGE: &str = "\
Usage: memorychecker                     list drives
       memorychecker <disk> [iterations] [--replug]
                                         test a drive (ERASES it)
iterations: how many random blocks to test, 2000 if not given; more takes longer and narrows
          the result
--replug: before checking, wait for you to unplug the drive and plug it back in, which also
          proves that the data survives without power
Exit code: 0 genuine, 1 fake or failing, 2 could not test";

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
        Some(&[number]) => (number, Params::default().samples),
        Some(&[number, iterations]) if iterations > 0 => (number, iterations.into()),
        _ => return Err(io::Error::other(USAGE)),
    };

    let disk = RawDisk::open(number)?;
    let info = disk.info()?;
    println!("Disk {number}: {}, claims {}", info.model, gb(info.size));
    for line in disk::contents(number) {
        println!("  {line}");
    }
    let params = Params { samples: iterations, ..Default::default() };
    let (bytes, share) = probe::cost(info.size, &params);
    println!("{iterations} iterations: writes about {}, proves up to {:.2}% of the drive real", gb(bytes), share * 100.0);
    println!("This destroys the data on this drive. Type ERASE {number} to continue:");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim() != format!("ERASE {number}") {
        return Err(io::Error::other("cancelled, nothing was written"));
    }

    let started = Instant::now();
    let outcome = memorychecker::test(disk, &info, &params, !flags.is_empty(), |step| match step {
        Step::Progress(stage, percent) => eprint!("\r{stage}: {percent}%   "),
        Step::Unplug => println!("\rUnplug the drive, wait 10 seconds, and plug it back in. Do not format it."),
    })?;
    eprint!("\r                    \r");
    println!("{}. {}", outcome.title, outcome.details);
    println!("Took {:.0?}. Create a new partition in Disk Management before using the drive again.", started.elapsed());
    Ok(outcome.genuine)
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
