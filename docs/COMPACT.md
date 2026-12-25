# Compression

`chugun compact` compresses the store and the target directories that chugun knows, in place, with the compression of APFS. The size of a file, its bytes, its mode and its modification time stay the same. An access control list on a file is lost. A build and each program read the plain bytes. This document describes macOS, and the section "Linux" describes the difference.

A clone of a compressed file shares its space, so a hit from a compressed object gives a compressed file and takes no space of its own.

## When it runs

The background process that collects the store (`docs/STORE_GC.md`) also compresses, at low priority, after the collection. `compress = false` in `config.toml` stops this, and `auto = false` stops the collection too. A profile that a build uses waits: the process looks again at that profile each minute, at most 30 times. The log of the store gets the line `compacted label=compact files=<n> bytes=<n> now=<n>`, and at its end the number of problems with the first one. The two sizes count each clone as a full file, so the disk gains less than their difference.

## What it changes

- Each object of the store with at least 16 KiB.
- Each such file that rustc made in `build`, `deps`, `examples` and `incremental` of a profile directory in which chugun served a unit.
- A program at the top of the profile, when it has the bytes of a file in those directories.

These files stay as they are:

- Each file in the `OUT_DIR` of a build script. A program can hold one open while it runs without the lock of Cargo, and its later writes would go to the replaced file. A replacement also changes the time of the directory, and Cargo runs a build script again when it watches that directory.
- A file beside the output of rustc that is no program and has no extension of rustc, because a test can write there.
- Any other file at the top of the profile.
- A file with a hard link outside the profile, and a file with a flag, such as `uchg`.
- Each file of a profile on another volume than the store.

A file that came from the store becomes a clone of the object, and waits while the object is not compressed. A program at the top becomes a clone of the file that Cargo copied it from.

## Rules

1. `ditto` makes the compressed copy from a clone, in a private directory in the store. In the target directory, the private directory made `cargo clean` fail.
2. chugun compares all bytes of the copy with the file. A copy with one other byte is not used.
3. The copy gets the mode and the modification time of the file, and goes to the disk before it takes a name.
4. The rename happens under the lock of the profile that Cargo holds for a whole build, and only when the file has the same fingerprint (device, inode, size, mtime, ctime) as before the copy. A profile in use, or a path with a lease, is left alone. The listing of the profile also holds the lock. Rules 1 to 3 run without it, so a build does not wait for them.
5. An object of the store is replaced under the shared store lock, so the collector cannot delete it in between, and a deleted object does not come back.
6. The rename exchanges the two files. It fails when the file is gone, so a deleted file does not come back.
7. A file that cannot be read or replaced stays, and the run goes on with the next one. An error in one profile does not stop the others.
8. A killed run leaves a directory `staging/compact-<pid>-<n>` in the store. The collector removes it after one hour.

A `rm -rf` that lists a directory in the instant of a rename can miss a name and stop with "Directory not empty". A second `rm -rf` then works. In 28 deletions of a real target directory during a compression this did not occur.

An open for writing makes APFS store the plain bytes again. For this reason a hit sets the modification time through a read-only descriptor.

The change time of a replaced file is new, so chugun reads the file once more to get its digest.

## Linux

No common file system of Linux compresses one file on request in a way that chugun can check. So chugun compresses only its store, and the target directories stay as they are.

- `chugun compact` first makes a clone of a small file in the store. Where that works, as on btrfs, an object shares its space with the target directories, and the store stays plain.
- Elsewhere, as on ext4, each object is a copy of its own. chugun packs each object of at least 16 KiB with LZ4. A hit unpacks it.
- A packed object is at `<store>/packed/sha256/<2 hex>/<62 hex>`. It holds the length of the plain bytes, an LZ4 frame with a checksum, and a fixed end. So chugun finds a file that is cut or damaged. The compile then runs plain.
- chugun unpacks the new file and compares the digest with the key before the file gets its name. Only then the plain object goes. A killed run leaves an object with one file or with both, and each reader looks for the plain one first.
- The work on one object holds the shared store lock, so the collector cannot delete the object in between.
- An older chugun does not find a packed object. For it, the record is a miss.
