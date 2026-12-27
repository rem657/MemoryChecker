# MemoryChecker

Finds the real capacity of a USB drive or memory card in minutes instead of days, by writing and
re-reading a few thousand random blocks instead of all of them.

**It erases the drive.** Windows only for now.

```powershell
cargo build --release
.\target\release\memorychecker-gui.exe
```

Pick a drive, choose the number of iterations (random blocks to test), and confirm. Windows asks for
administrator rights when the window opens. More iterations take longer and narrow the result; the
window shows how much each choice writes and proves. You can also have it pause for you to unplug
the drive halfway, to prove the data survives without power.

The same test from a terminal opened as administrator:

```powershell
.\target\release\memorychecker.exe              # list drives
.\target\release\memorychecker.exe 5            # test disk 5
.\target\release\memorychecker.exe 5 10000      # 10000 iterations instead of 2000
.\target\release\memorychecker.exe 5 --replug   # pause to unplug the drive halfway
```

Both show what is on the drive and ask before erasing it. They refuse the drive Windows runs from,
all internal drives, and drives with files open. The partitions are removed, so the drive has no
letter afterwards: create a new one in Disk Management.

## How it works

1. **Random samples.** The drive is cut into as many equal parts as there are iterations (2000 by
   default) and one random 256 KiB block is tested in each. If 3% of the blocks keep their data, about 3% of the capacity is real. The 95%
   confidence range is a Wilson score interval.
2. **Alias net.** Some fakes send every address past the real end back to the start. A random
   sample almost never hits the same spot twice, so sampling alone would call these genuine. An
   extra ~2√N blocks (about 3000 for 2 TB) are placed so that every possible distance, in whole
   MiB, separates some pair of them. Whatever the real size is, two of them collide, and because
   each sector contains its own address, the collision gives the exact real size.
3. **Ballast.** 1024 more blocks (256 MiB) are written last and not scored, so that a fake cannot
   pass by answering from its cache.

All writes finish before the first read, and every run uses new random data.

## Limits

- A fake with a cache much larger than 256 MiB can look bigger than it is. Pausing to unplug
  the drive rules out memory that needs power.
- A genuine result means at least 99.8% of the capacity is real (95% confidence, 2000 iterations). It
  is not a health check: a few bad spots can be missed.
- A drive that wraps at a size that is not a whole number of MiB, and is more than about half of
  what it claims, can be missed.

## Development

`cargo test` runs the method against simulated fakes: dropped writes, I/O errors, wrapped
addresses, a shared window, a cache, and a drive that disconnects.
