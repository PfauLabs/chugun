# Compression

`kiln compact` compresses the store and the target directories that kiln knows, in place, with the compression of APFS. The size of a file, its bytes, its mode and its modification time stay the same. A build and each program read the plain bytes. On another system than macOS the command does nothing.

A clone of a compressed file shares its space, so a hit from a compressed object gives a compressed file and takes no space of its own.

## When it runs

The background process that collects the store (`docs/STORE_GC.md`) also compresses, at low priority, after the collection. `compress = false` in `config.toml` stops this, and `auto = false` stops the collection too. A profile that a build uses waits: the process looks again each minute, at most 30 times. The log of the store gets the line `compacted label=compact files=<n> bytes=<n> now=<n>`. The two sizes count each clone as a full file, so the disk gains less than their difference.

## What it changes

- Each object of the store with at least 16 KiB.
- Each such file in `build`, `deps`, `examples` and `incremental` of a profile directory in which kiln served a unit. A file with a hard link outside the profile stays as it is.
- A program at the top of the profile, when it has the bytes of a file in those directories. Any other file there stays as it is.

A file that came from the store becomes a clone of the object. A program at the top becomes a clone of the file that Cargo copied it from.

## Rules

1. `ditto` makes the compressed copy from a clone, in a private directory on the same volume.
2. kiln compares all bytes of the copy with the file. A copy with one other byte is not used.
3. The copy gets the mode and the modification time of the file, and goes to the disk before it takes a name.
4. The rename happens under the lock of the profile that Cargo holds for a whole build, and only when the file has the same fingerprint (device, inode, size, mtime, ctime) as before the copy. A profile in use, or a path with a lease, is left alone. Rules 1 to 3 run without the lock, so a build does not wait for them.
5. An object of the store is replaced under the shared store lock, so the collector cannot delete it in between, and a deleted object does not come back.
6. A killed run leaves a directory `.kiln-compact-<pid>-<n>`. The next run removes it when that process is gone.

An open for writing makes APFS store the plain bytes again. For this reason a hit sets the modification time through a read-only descriptor.

The change time of a replaced file is new, so kiln reads the file once more to get its digest.
