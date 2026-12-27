//! What the command line and the window share.

pub mod disk;
pub mod probe;

use std::hash::{BuildHasher, RandomState};
use std::io;

use disk::{Info, RawDisk};
use probe::{Params, Report};

pub enum Step {
    Progress(&'static str, usize),
    /// The person has to unplug the drive and plug it back in now.
    Unplug,
}

pub struct Outcome {
    pub genuine: bool,
    pub title: &'static str,
    pub details: String,
}

pub fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// Erases and tests a drive. `agreed` is the drive the person agreed to erase.
pub fn test(
    mut disk: RawDisk,
    agreed: &Info,
    params: &Params,
    replug: bool,
    mut on: impl FnMut(Step),
) -> io::Result<Outcome> {
    // Disk numbers are reused, and a card reader can get another card while we wait for an answer.
    if disk.info()? != *agreed {
        return Err(io::Error::other("the drive changed, nothing was written"));
    }
    disk.clear_partitions()?;
    let seed = RandomState::new().hash_one(0);
    let plan = probe::write(&mut disk, params, seed, progress("Writing", &mut on))?;
    if replug {
        drop(disk);
        on(Step::Unplug);
        disk = disk::wait_for_replug(agreed)?;
    }
    let report = probe::check(&mut disk, params, seed, &plan, progress("Checking", &mut on))?;
    Ok(outcome(&report, agreed.size))
}

/// Reports a step only when its percentage changes.
fn progress(stage: &'static str, on: &mut impl FnMut(Step)) -> impl FnMut(usize, usize) {
    let mut shown = None;
    move |done, total| {
        let percent = done * 100 / total;
        if shown != Some(percent) {
            shown = Some(percent);
            on(Step::Progress(stage, percent));
        }
    }
}

fn outcome(r: &Report, size: u64) -> Outcome {
    let kept = format!("{} of {} random blocks kept their data", r.good_samples, r.samples);
    let (title, details) = if let Some(real) = r.wrap {
        ("FAKE", format!("Real size: {} ({real} bytes), after which addresses start over.", gb(real)))
    } else if r.aliased {
        ("FAKE", format!("Different addresses share the same storage. Real size: at most {}.", gb(r.high)))
    } else if r.genuine {
        ("GENUINE", format!("{kept}, so at least {} is real (95% confidence).", gb(r.low)))
    } else {
        let estimate = gb((size as f64 * r.good_samples as f64 / r.samples as f64) as u64);
        let range = format!("{} to {} (95% confidence)", gb(r.low), gb(r.high));
        let edge = r.edge.map_or("Bad blocks are mixed with good ones: this may be a failing drive.".into(), |(good, bad)| {
            format!("Everything up to {} worked and everything from {} on failed.", gb(good), gb(bad))
        });
        ("FAKE OR FAILING", format!("{kept}.\nEstimated real size: {estimate}, range {range}.\n{edge}"))
    };
    Outcome { genuine: r.genuine, title, details }
}
