# Compression

`chugun compact` compresses the store and the target directories that chugun knows, in place, with the compression of APFS, btrfs or NTFS. The size of a file, its bytes, its mode and its modification time stay the same. An access control list on a file is lost. A build and each program read the plain bytes. This document describes macOS. The sections "btrfs" and "Linux without compression" describe the differences.

A clone of a compressed file shares its space, so a hit from a compressed object gives a compressed file and takes no space of its own.

## When it runs

The background process that collects the store (`docs/STORE_GC.md`) also compresses, at low priority, after the collection. `compress = false` in `config.toml` stops this, and `auto = false` stops the collection too. A profile that a build uses waits: the process looks again at that profile each minute, at most 30 times. The log of the store gets the line `compacted label=compact files=<n> bytes=<n> now=<n> shared=<n>`, and at its end the number of problems with the first one. The two sizes count each clone as a full file, so the disk gains less than their difference. The section "Equal parts" describes `shared`, which is 0 on other systems than Linux.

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
5. An object of the store is replaced under the lock of the collector, so the collector cannot delete it in between, and a deleted object does not come back. The shared store lock does the same against a collector of chugun 0.4.5 or older. No build waits for one of the two.
6. The rename exchanges the two files. It fails when the file is gone, so a deleted file does not come back.
7. A file that cannot be read or replaced stays, and the run goes on with the next one. An error in one profile does not stop the others.
8. A killed run leaves a directory `staging/compact-<pid>-<n>` in the store. The collector removes it after one hour.

A `rm -rf` that lists a directory in the instant of a rename can miss a name and stop with "Directory not empty". A second `rm -rf` then works. In 28 deletions of a real target directory during a compression this did not occur.

An open for writing makes APFS store the plain bytes again. For this reason a hit sets the modification time through a read-only descriptor.

The change time of a replaced file is new, so chugun reads the file once more to get its digest.

## btrfs

On Linux, btrfs does the same with zstd. All rules above hold there, with these differences:

- In place of `ditto`, chugun asks btrfs to write the clone again with zstd (`BTRFS_IOC_DEFRAG_RANGE`). This needs no root and no mount option. Unlike the option `compress` of a mount or an attribute of the file, it also compresses a file whose start looks random.
- A file counts as compressed when btrfs says so for one of its extents (`FIEMAP`). A volume with `compress` can hold some files compressed already, and those stay.
- chugun first compresses a small file in the store. Where that has no effect, as on a volume or in a directory with `nodatacow`, nothing is compressed.
- `du` shows the plain size of a compressed file, and only root can ask for the real one. chugun takes the distance to the next extent of the file as the size of an extent. So its numbers, and the usage that it compares with `cap_gb`, can be too high but never too low.
- Two subvolumes count as two volumes.

### Equal parts

After an edit, the new library of a crate and the old one are two files, and most of their bytes are the same. btrfs can keep such parts once. After the compression, chugun looks at each compressed extent (at most 128 KiB of plain bytes) of the store and of the target directories, and lets equal ones share their space (`FIDEDUPERANGE`).

- The kernel locks the two files, compares the bytes and shares them in one step. So this needs no lock, and works on a file that a program has open. The bytes, the inode, the modification time and the change time of a file stay the same, so chugun does not read the file again for its digest.
- `<store>/parts` holds the place and a hash of each extent, with the inode, the size and the change time of its file. A run reads only files that changed or are new, and of these only the extents that share no space with a known one. A file that btrfs did not write to the disk yet waits for the next run. A line that is wrong or damaged costs space or a new read, and never changes a content.
- The next extent of a file with shared parts can be far away on the disk, so the distance to it says little about the size. So `<store>/parts` also holds the size of each extent from the first look at it, when its file was new, and the collection takes that size. A part that several files share counts in each one, so the usage that it compares with `cap_gb` is as high as without this step, or lower. `chugun sweep` looks at each file alone and can show too much.
- A profile that a build uses takes part too, with the files that are compressed already.
- An extent that btrfs could not compress stays as it is, because a shared part of a large extent keeps all of it on the disk.
- After an edit, the new files take their full space until the next run.
- The report and the log (`shared=<bytes>`) count the plain bytes, so the disk gains about a third of them.

Two worktrees with all tests, after an edit of a low crate in one of them: for chugun itself, 3929 MB came to 1065 MB with the compression and to 816 MB with the equal parts. For helix, 10377 MB came to 2839 MB and to 2228 MB.

ripgrep in two worktrees with all tests took 2342 MB with Cargo, 1187 MB with chugun, and 375 MB after `chugun compact`.

## NTFS

On Windows, chugun uses the compression that Windows has for programs (`compact /EXE:XPRESS16K`). All rules above hold there, with these differences:

- NTFS has no clones. Each worktree has a copy of its own, and a hit gives a plain file. The next run compresses it.
- An open for writing makes NTFS store the plain bytes again. chugun therefore does not flush the copy to the disk before it replaces the file. After a power loss, a file can be damaged, as each file that rustc wrote just before.
- Windows has no call that exchanges two files and keeps the compression. chugun looks whether the file is there and then renames the copy over it. A file that somebody deletes between these two steps comes back. The lock of Cargo is held at that time, so no build does this.
- ReFS has clones and no such compression. There, the objects share their space with the target directories, and the files stay plain.

## Linux without compression

ext4 and XFS cannot compress a file that programs then read as before. There, the target directories stay as they are.

- `chugun compact` makes a clone of a small file in the store. Where that works, as on XFS, an object shares its space with the target directories, and the store stays plain.
- Elsewhere, as on ext4, each object is a copy of its own. chugun packs each object of at least 16 KiB with LZ4. A hit unpacks it.
- A packed object is at `<store>/packed/sha256/<2 hex>/<62 hex>`. It holds the length of the plain bytes, an LZ4 frame with a checksum, and a fixed end. So chugun finds a file that is cut or damaged. The compile then runs plain.
- chugun unpacks the new file and compares the digest with the key before the file gets its name. Only then the plain object goes. A killed run leaves an object with one file or with both, and each reader looks for the plain one first.
- The work on one object holds the lock of the collector, so the collector cannot delete the object in between.
- An older chugun does not find a packed object. For it, the record is a miss.

## A volume on ext4

`chugun volume` gives a machine with ext4 the clones and the compression of btrfs. `chugun init` and `chugun doctor` name the command there. It makes these things:

- `~/.local/share/chugun/volume.btrfs` (or below `XDG_DATA_HOME`): a sparse file with a btrfs. Its size is nine tenths of the free space, and it takes only the space that is in use.
- `~/.local/share/chugun/volume`: the mount point, with the directories `store` and `build`. A line in `/etc/fstab` mounts it at each start. The option `discard` gives the space of deleted files back to ext4 at once. With `discard=async`, most of the space that a compression frees did not come back.
- A link to `store` in the place of the store. The old store goes, because its objects are packed for ext4 and would share no space.
- `build.build-dir` in the Cargo configuration of the user, with the value `<volume>/build/{workspace-root}/.chugun-build`. Cargo then puts there all but the finished programs, which stay in `target`.

These rules hold:

- The command changes `/etc/fstab` only after the mount worked, and through a rename. When a step fails, it deletes the file and changes no setting.
- Without the mount, the directories `store` and `build` on ext4 below the mount point stand in. Builds work, and `chugun doctor` tells about it.
- The path of a build directory holds the path of its workspace. A collection deletes the build directories of workspaces that are gone, so `git worktree remove` frees the space at the next collection.
- The free space that `floor_gb` keeps is the smaller one of the volume and of ext4.
- `chugun sweep` needs the path of the build directory: `~/.local/share/chugun/volume/build/<workspace>/.chugun-build`.
- `chugun volume --remove` deletes the volume with the store and the build directories, and undoes each change.

Two worktrees of ripgrep with all tests took 2217 MB with Cargo on ext4. With the volume they took 363 MB in the file and 274 MB of programs in `target`.
