//! Capacity estimate from a few thousand random blocks.
//!
//! Every 512-byte sector we write names its own address, so on re-reading we can tell "the write
//! was dropped" from "another address landed here" (a fake that wraps around its real size).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

pub const SLOT: u64 = 1 << 20; // blocks start on 1 MiB boundaries
const SECTOR: u64 = 512;

pub trait Disk {
    fn size(&self) -> io::Result<u64>;
    fn read_at(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()>;
    fn write_at(&mut self, buf: &[u8], offset: u64) -> io::Result<()>;
}

pub struct Params {
    pub samples: u64,
    pub block: usize,
    /// Extra blocks written last and not scored: they push the scored ones out of a fake's cache.
    pub ballast: u64,
}

impl Default for Params {
    fn default() -> Self {
        Params { samples: 2000, block: 256 * 1024, ballast: 1024 }
    }
}

#[derive(Debug)]
pub struct Report {
    pub samples: u64,
    pub good_samples: u64,
    /// 95% confidence range for the real capacity, in bytes, from the random samples alone.
    pub low: u64,
    pub high: u64,
    /// Every tested block kept its data.
    pub genuine: bool,
    /// All good blocks lie before the first number, all bad ones start at or after the second.
    pub edge: Option<(u64, u64)>,
    /// Some addresses share storage.
    pub aliased: bool,
    /// The address space repeats with exactly this period, so this is the real size.
    pub wrap: Option<u64>,
}

pub fn mix(x: u64) -> u64 {
    // splitmix64
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn fill(buf: &mut [u8], seed: u64, offset: u64) {
    for (lba, sector) in (offset / SECTOR..).zip(buf.as_chunks_mut::<{ SECTOR as usize }>().0) {
        let key = mix(seed ^ lba);
        for (i, word) in sector.as_chunks_mut().0.iter_mut().enumerate() {
            let value = if i == 0 { lba } else { mix(key ^ i as u64) };
            *word = value.to_le_bytes();
        }
    }
}

/// The address this run wrote `sector` for, or None if this run did not write it.
fn origin(sector: &[u8], seed: u64) -> Option<u64> {
    let lba = u64::from_le_bytes(sector[..8].try_into().unwrap());
    let mut want = [0; SECTOR as usize];
    fill(&mut want, seed, lba.checked_mul(SECTOR)?);
    (want == sector).then_some(lba)
}

/// A zeroed buffer inside `memory`. Unbuffered I/O needs it aligned to the drive's physical sector.
pub fn aligned(memory: &mut Vec<u8>, len: usize) -> &mut [u8] {
    *memory = vec![0; len + 4096];
    let start = memory.as_ptr().align_offset(4096);
    &mut memory[start..start + len]
}

/// Slots to write, in order; the first `scored` of them are read back.
pub struct Plan {
    size: u64,
    writes: Vec<u64>,
    scored: usize,
    samples: Vec<u64>,
}

/// Slots whose pairwise differences cover every distance up to the last multiple of the stride, so
/// a drive that wraps at any whole number of slots must overwrite one of them with another.
fn alias_net(slots: u64) -> impl Iterator<Item = u64> {
    let stride = slots.isqrt().next_power_of_two();
    (0..stride.min(slots)).chain((1..slots.div_ceil(stride)).map(move |i| i * stride))
}

fn plan(size: u64, params: &Params, mut random: impl FnMut(u64) -> u64) -> Plan {
    let slots = size / SLOT;
    // One random slot from each of n equal strata: never less accurate than fully random picks.
    let n = params.samples.min(slots);
    let edge = |i: u64| (i as u128 * slots as u128 / n as u128) as u64;
    let samples: Vec<u64> = (0..n).map(|i| edge(i) + random(edge(i + 1) - edge(i))).collect();

    let mut seen = HashSet::new();
    let mut writes: Vec<u64> =
        alias_net(slots).chain(samples.iter().copied()).filter(|&s| seen.insert(s)).collect();
    for i in (1..writes.len()).rev() {
        writes.swap(i, random(i as u64 + 1) as usize);
    }
    let scored = writes.len();
    for _ in 0..params.ballast {
        let slot = random(slots);
        if seen.insert(slot) {
            writes.push(slot);
        }
    }
    Plan { size, writes, scored, samples }
}

/// 95% Wilson score interval for a proportion.
fn wilson(good: u64, n: u64) -> (f64, f64) {
    let (n, p, z2) = (n as f64, good as f64 / n as f64, 1.96f64 * 1.96);
    let mid = p + z2 / (2.0 * n);
    let half = (z2 * (p * (1.0 - p) / n + z2 / (4.0 * n * n))).sqrt();
    (((mid - half) / (1.0 + z2 / n)).max(0.0), ((mid + half) / (1.0 + z2 / n)).min(1.0))
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// A failed read or write counts as a bad block, unless the drive itself is unusable: then a
/// result would accuse a drive that was merely unplugged or locked.
fn check_alive(disk: &impl Disk, size: u64, result: io::Result<()>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(e),
        Err(e) => match disk.size() {
            Ok(now) if now == size => Ok(false),
            _ => Err(io::Error::other(format!("the drive disconnected or changed during the test ({e})"))),
        },
    }
}

/// Bytes a test writes, and the share of the drive proven real if every random block passes.
pub fn cost(size: u64, params: &Params) -> (u64, f64) {
    let slots = size / SLOT;
    let samples = params.samples.min(slots);
    let blocks = alias_net(slots).count() as u64 + samples + params.ballast;
    (blocks * params.block as u64, wilson(samples, samples).0)
}

/// Writes the test blocks. Overwrites data all over `disk`.
pub fn write(
    disk: &mut impl Disk,
    params: &Params,
    seed: u64,
    mut progress: impl FnMut(usize, usize),
) -> io::Result<Plan> {
    let size = disk.size()?;
    if size < SLOT || params.samples == 0 {
        return Err(io::Error::other("need a drive of at least 1 MiB and at least 1 sample"));
    }
    let mut state = seed;
    let plan = plan(size, params, |n| {
        state = mix(state);
        state % n
    });

    let mut memory = Vec::new();
    let buf = aligned(&mut memory, params.block);

    for (i, slot) in plan.writes.iter().enumerate() {
        progress(i, plan.writes.len());
        fill(buf, seed, slot * SLOT);
        let result = disk.write_at(buf, slot * SLOT);
        check_alive(disk, size, result)?; // a failed write shows up as a bad block in check()
    }
    Ok(plan)
}

/// Reads the scored blocks back and works out the real size.
pub fn check(
    disk: &mut impl Disk,
    params: &Params,
    seed: u64,
    plan: &Plan,
    mut progress: impl FnMut(usize, usize),
) -> io::Result<Report> {
    let size = plan.size;
    let mut memory = Vec::new();
    let buf = aligned(&mut memory, params.block);
    let mut good = HashMap::new();
    let mut period = 0; // greatest common divisor of all alias distances, in sectors
    for (i, &slot) in plan.writes[..plan.scored].iter().enumerate() {
        progress(i, plan.scored);
        let result = disk.read_at(buf, slot * SLOT);
        let mut ok = check_alive(disk, size, result)?;
        if ok {
            for (lba, sector) in (slot * SLOT / SECTOR..).zip(buf.as_chunks::<{ SECTOR as usize }>().0) {
                let from = origin(sector, seed);
                ok &= from == Some(lba);
                period = gcd(period, from.map_or(0, |from| from.abs_diff(lba)));
            }
        }
        good.insert(slot, ok);
    }

    let samples = plan.samples.len() as u64;
    let good_samples = plan.samples.iter().filter(|s| good[s]).count() as u64;
    let (low, high) = wilson(good_samples, samples);
    let last_good = good.iter().filter(|(_, ok)| **ok).map(|(s, _)| s * SLOT + params.block as u64).max();
    let first_bad = good.iter().filter(|(_, ok)| !**ok).map(|(s, _)| s * SLOT).min();
    let aliased = period != 0;
    Ok(Report {
        samples,
        good_samples,
        low: (low * size as f64) as u64,
        high: (high * size as f64) as u64,
        genuine: first_bad.is_none(),
        edge: first_bad.map(|bad| (last_good.unwrap_or(0), bad)).filter(|(g, b)| !aliased && g <= b),
        aliased,
        wrap: (aliased && explains(plan, &good, period, params.block)).then_some(period * SECTOR),
    })
}

/// Would a drive that simply wraps every `period` sectors have given these results? Rules out
/// fakes where only the addresses past the real end share storage.
fn explains(plan: &Plan, good: &HashMap<u64, bool>, period: u64, block: usize) -> bool {
    let len = block as u64 / SECTOR;
    let start = |slot: u64| slot * SLOT / SECTOR % period;
    // The last write at each physical position. One entry per block: per sector would take gigabytes.
    let last: BTreeMap<u64, usize> = plan.writes.iter().enumerate().map(|(i, &slot)| (start(slot), i)).collect();
    let agree = plan.writes[..plan.scored].iter().enumerate().filter(|&(i, slot)| {
        let at = start(*slot);
        let kept = last.range(at.saturating_sub(len - 1)..at + len).all(|(_, &latest)| latest <= i);
        good[slot] == kept
    });
    agree.count() * 100 >= plan.scored * 99 // tolerate a few plain bad blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const GB: u64 = 1_000_000_000;
    const ADVERTISED: u64 = 2_048_408_248_320;

    /// What a simulated drive does with addresses past its real size.
    enum Fake {
        No,
        Drop,
        Fail,
        Wrap,
        /// Everything past the end lands in the last `n` bytes of real storage.
        Window(u64),
        /// Dropped, but the last `n` sectors written past the end can still be read.
        Cache(usize),
        /// Leaves the bus.
        Vanish,
        Locked,
    }

    struct Sim {
        real: u64,
        fake: Fake,
        sectors: HashMap<u64, Vec<u8>>,
        cache: VecDeque<(u64, Vec<u8>)>,
        gone: bool,
    }

    impl Sim {
        fn new(real: u64, fake: Fake) -> Self {
            Sim { real, fake, sectors: HashMap::new(), cache: VecDeque::new(), gone: false }
        }
        /// Physical sector behind a logical one, if any.
        fn map(&self, lba: u64) -> Option<u64> {
            let real = self.real / SECTOR;
            match self.fake {
                _ if lba < real => Some(lba),
                Fake::No => Some(lba),
                Fake::Wrap => Some(lba % real),
                Fake::Window(n) => Some(real - n / SECTOR + (lba - real) % (n / SECTOR)),
                _ => None,
            }
        }
        fn access(&mut self, offset: u64) -> io::Result<()> {
            match self.fake {
                Fake::Locked => Err(io::ErrorKind::PermissionDenied.into()),
                Fake::Fail if offset >= self.real => Err(io::Error::other("I/O error")),
                Fake::Vanish if offset >= self.real => {
                    self.gone = true;
                    Err(io::Error::other("no such device"))
                }
                _ => Ok(()),
            }
        }
    }

    impl Disk for Sim {
        fn size(&self) -> io::Result<u64> {
            if self.gone { Err(io::Error::other("gone")) } else { Ok(ADVERTISED) }
        }
        fn write_at(&mut self, buf: &[u8], offset: u64) -> io::Result<()> {
            self.access(offset)?;
            for (lba, data) in (offset / SECTOR..).zip(buf.chunks(SECTOR as usize)) {
                if let Some(at) = self.map(lba) {
                    self.sectors.insert(at, data.to_vec());
                } else if let Fake::Cache(n) = self.fake {
                    self.cache.push_back((lba, data.to_vec()));
                    if self.cache.len() > n {
                        self.cache.pop_front();
                    }
                }
            }
            Ok(())
        }
        fn read_at(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
            self.access(offset)?;
            for (lba, out) in (offset / SECTOR..).zip(buf.chunks_mut(SECTOR as usize)) {
                let cached = self.cache.iter().find(|(at, _)| *at == lba).map(|(_, data)| data);
                match self.map(lba).and_then(|at| self.sectors.get(&at)).or(cached) {
                    Some(data) => out.copy_from_slice(data),
                    None => out.fill(0),
                }
            }
            Ok(())
        }
    }

    fn test(real: u64, fake: Fake, seed: u64) -> io::Result<Report> {
        let params = Params { block: 4096, ..Params::default() };
        let mut disk = Sim::new(real, fake);
        let plan = write(&mut disk, &params, seed, |_, _| {})?;
        check(&mut disk, &params, seed, &plan, |_, _| {})
    }

    #[test]
    fn genuine_drive_passes() {
        let r = test(ADVERTISED, Fake::No, 1).unwrap();
        assert!(r.genuine && !r.aliased && r.edge.is_none(), "{r:?}");
        assert!(r.low as f64 > ADVERTISED as f64 * 0.998 && r.high == ADVERTISED, "{r:?}");
    }

    #[test]
    fn dropped_or_failing_writes_give_the_real_size() {
        for (seed, real) in [(1, 32 * GB), (2, 64 * GB), (3, 500 * GB), (4, 1900 * GB)] {
            for fake in [Fake::Drop, Fake::Fail] {
                let r = test(real, fake, seed).unwrap();
                assert!(!r.genuine && !r.aliased, "{r:?}");
                assert!(r.low <= real && real <= r.high, "{real} {r:?}");
                let (good, bad) = r.edge.unwrap();
                assert!(good <= real + 4096 && real <= bad + SLOT && bad - good < 3 * GB, "{real} {r:?}");
            }
        }
    }

    #[test]
    fn wrapping_drive_gives_the_exact_size() {
        // Random samples alone almost never collide, so these would pass as genuine without the net.
        for seed in 0..12 {
            let real = (8_000 + mix(seed) % 1_900_000) * SLOT;
            let r = test(real, Fake::Wrap, seed).unwrap();
            assert!(!r.genuine, "{real} {r:?}");
            assert_eq!(r.wrap, Some(real), "{r:?}");
        }
    }

    #[test]
    fn wrap_that_only_partly_overlaps_blocks_is_exact() {
        let real = 500_000 * SLOT + 4 * SECTOR;
        assert_eq!(test(real, Fake::Wrap, 1).unwrap().wrap, Some(real));
    }

    #[test]
    fn shared_window_is_fake_but_not_mistaken_for_a_wrap() {
        let r = test(64 * 1024 * SLOT, Fake::Window(8 * 1024 * SLOT), 1).unwrap();
        assert!(!r.genuine && r.aliased && r.wrap.is_none(), "{r:?}");
    }

    #[test]
    fn cache_does_not_hide_dropped_writes() {
        let real = 64 * GB;
        let r = test(real, Fake::Cache(900 * 8), 1).unwrap();
        assert!(r.low <= real && real <= r.high && r.edge.is_some(), "{r:?}");
    }

    #[test]
    fn unusable_drive_is_an_error_not_a_verdict() {
        assert!(test(64 * GB, Fake::Vanish, 1).is_err());
        assert_eq!(test(64 * GB, Fake::Locked, 1).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn net_covers_every_distance() {
        for slots in [1, 2, 3, 100, 4096, 10_007] {
            let net: Vec<u64> = alias_net(slots).collect();
            assert!(net.iter().all(|&s| s < slots));
            let gaps: HashSet<u64> = net.iter().flat_map(|a| net.iter().map(move |b| a.abs_diff(*b))).collect();
            assert!((1..=*net.last().unwrap()).all(|d| gaps.contains(&d)), "{slots}");
        }
    }
}
