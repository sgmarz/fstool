#!/usr/bin/env python3
"""mzcheck: check an MZFAT image against the rules in MZFAT.adoc.

This program was written from the specification (MZFAT.adoc), not from
fstool's source code, so you can use it to test your own MZFAT
implementation. It never modifies the image.

Usage:
    mzcheck.py disk.img                  check every rule of section 9
    mzcheck.py disk.img --list           also list every file
    mzcheck.py disk.img --extract PATH   write a file's contents to stdout

Exit status: 0 if the image is consistent, 1 if a rule is broken,
2 if the image cannot be read at all.
"""
import argparse
import struct
import sys

# Section 4: special FAT values.
FAT_FREE = 0x00000000
FAT_END = 0xFFFFFFFF
FAT_RESERVED = 0xFFFFFFFE

# Section 5: directory entry types.
TYPE_NAMES = {
    1: "regular",
    2: "directory",
    3: "symlink",
    4: "char-device",
    5: "block-device",
    6: "fifo",
    7: "socket",
}

ENTRY_SIZE = 64
NAME_MAX = 32
SYMLINK_MAX = 4095


class Fatal(Exception):
    """The image is too broken to check any further."""


class Checker:
    def __init__(self, image):
        self.img = image
        self.errors = []
        # Every file found while walking the tree: path -> (type, entry, blocks)
        self.files = {}
        # Which file owns each data block (to find blocks used twice).
        self.owner = {}

    def error(self, message):
        self.errors.append(message)

    # ------------------------------------------------------------------
    # Section 3: the superblock
    # ------------------------------------------------------------------
    def read_superblock(self):
        img = self.img
        if len(img) < 128:
            raise Fatal("the image is smaller than a superblock")
        if img[0:8] != b"MZFAT\0\0\0":
            raise Fatal("bad signature: this is not an MZFAT image")
        version, bs, total, fat_blocks = struct.unpack_from("<IIII", img, 8)
        if version != 1:
            raise Fatal(f"unsupported version {version}")
        if bs & (bs - 1) != 0 or not 512 <= bs <= 65536:
            raise Fatal(f"block_size {bs} is not a power of two from 512 to 65536")
        if total > 0xFFFFFFF0:
            raise Fatal(f"total_blocks {total} is too large")
        if fat_blocks != -(-total * 4 // bs):
            raise Fatal(
                f"fat_blocks is {fat_blocks}, but ceil({total} * 4 / {bs}) = {-(-total * 4 // bs)}"
            )
        if 1 + fat_blocks >= total:
            raise Fatal("the volume has no data area")
        if len(img) < total * bs:
            raise Fatal(f"the image is {len(img)} bytes, but the file system needs {total * bs}")
        if any(img[24:64]):
            self.error("superblock: reserved bytes 24-63 are not zero")
        if any(img[128:bs]):
            self.error("superblock: bytes 128 to the end of block 0 are not zero")
        self.bs = bs
        self.total = total
        self.fat_blocks = fat_blocks
        self.data_start = 1 + fat_blocks

    # ------------------------------------------------------------------
    # Section 4: the FAT
    # ------------------------------------------------------------------
    def read_fat(self):
        entries = self.fat_blocks * self.bs // 4
        self.fat = struct.unpack_from(f"<{entries}I", self.img, self.bs)
        for n in range(self.data_start):
            if self.fat[n] != FAT_RESERVED:
                self.error(f"FAT[{n}] is {self.fat[n]:#010x}, should be RESERVED (rule 2)")
        for n in range(self.total, entries):
            if self.fat[n] != FAT_RESERVED:
                self.error(f"FAT[{n}] (padding) is {self.fat[n]:#010x}, should be RESERVED (rule 2)")
                break
        for n in range(self.data_start, self.total):
            v = self.fat[n]
            if 0xFFFFFFF0 <= v <= 0xFFFFFFFD:
                self.error(f"FAT[{n}] holds the unused value {v:#010x}")

    def chain(self, first, path):
        """Section 8.1: the blocks of a file, checking rules 3 and 4."""
        blocks = []
        b = first
        if b == 0:
            return blocks
        while True:
            if not self.data_start <= b < self.total:
                self.error(f"{path}: chain points to block {b}, outside the data area (rule 3)")
                return blocks
            if b in self.owner:
                if self.owner[b] == path:
                    self.error(f"{path}: chain has a loop at block {b} (rule 3)")
                else:
                    self.error(f"{path}: block {b} is also used by {self.owner[b]} (rule 4)")
                return blocks
            self.owner[b] = path
            blocks.append(b)
            nxt = self.fat[b]
            if nxt == FAT_END:
                return blocks
            if nxt in (FAT_FREE, FAT_RESERVED):
                self.error(f"{path}: chain reaches block {b} whose FAT entry is {nxt:#010x} (rule 3)")
                return blocks
            b = nxt

    def block(self, n):
        return self.img[n * self.bs:(n + 1) * self.bs]

    # ------------------------------------------------------------------
    # Section 5: directory entries
    # ------------------------------------------------------------------
    @staticmethod
    def entry(raw):
        (etype, name_len, mode, uid, gid, first_block, size,
         atime, mtime, ctime, major, minor) = struct.unpack_from("<BBHHHIIIIIHH", raw, 0)
        return {
            "type": etype, "name_len": name_len, "mode": mode, "uid": uid, "gid": gid,
            "first_block": first_block, "size": size, "atime": atime, "mtime": mtime,
            "ctime": ctime, "major": major, "minor": minor,
            "name": raw[32:32 + min(name_len, NAME_MAX)], "raw": raw,
        }

    # ------------------------------------------------------------------
    # Sections 6 and 7: walk the directory tree from the root
    # ------------------------------------------------------------------
    def check(self):
        self.read_superblock()
        self.read_fat()
        root = self.entry(self.img[64:128])
        if root["type"] != 2:
            raise Fatal("the root entry (superblock byte 64) is not a directory")
        if root["name_len"] != 0:
            self.error("the root entry should have name_len 0")
        self.directory(root, "/")

        # Rule 5: every used data block belongs to some file.
        leaked = [n for n in range(self.data_start, self.total)
                  if self.fat[n] != FAT_FREE and n not in self.owner]
        if leaked:
            shown = ", ".join(map(str, leaked[:10])) + (" ..." if len(leaked) > 10 else "")
            self.error(f"{len(leaked)} block(s) are in use but belong to no file (rule 5): {shown}")
        self.free = sum(1 for n in range(self.data_start, self.total) if self.fat[n] == FAT_FREE)

    def directory(self, dentry, path):
        blocks = self.chain(dentry["first_block"], path)
        if dentry["size"] != len(blocks) * self.bs:
            self.error(f"{path}: directory size is {dentry['size']}, "
                       f"but it has {len(blocks)} block(s) of {self.bs} bytes (rule 6)")
        self.files[path] = (2, dentry, blocks)
        names = set()
        for b in blocks:
            data = self.block(b)
            for slot in range(self.bs // ENTRY_SIZE):
                raw = data[slot * ENTRY_SIZE:(slot + 1) * ENTRY_SIZE]
                e = self.entry(raw)
                if e["type"] == 0:
                    if any(raw):
                        self.error(f"{path}: free slot {slot} of block {b} is not all zeros (rule 8)")
                    continue
                name = e["name"]
                child = path.rstrip("/") + "/" + name.decode("utf-8", errors="replace")
                self.check_entry(e, child)
                if name in names:
                    self.error(f"{child}: duplicate name (rule 7)")
                names.add(name)
                if e["type"] == 2:
                    self.directory(e, child)
                else:
                    self.file(e, child)

    def check_entry(self, e, path):
        """Rule 7: type, name and mode."""
        name = e["name"]
        if not 1 <= e["name_len"] <= NAME_MAX:
            self.error(f"{path}: name_len {e['name_len']} is not between 1 and {NAME_MAX} (rule 7)")
        if b"/" in name or b"\0" in name or name in (b".", b".."):
            self.error(f"{path}: invalid name (rule 7)")
        if any(e["raw"][32 + e["name_len"]:64]):
            self.error(f"{path}: bytes after the name are not zero")
        if e["type"] not in TYPE_NAMES:
            self.error(f"{path}: invalid type {e['type']} (rule 7)")
        if e["mode"] & ~0o7777:
            self.error(f"{path}: mode {e['mode']:#o} has bits above 0o7777 (rule 7)")

    def file(self, e, path):
        """Rules 6 and 9 for everything that is not a directory."""
        t = e["type"]
        if t in (1, 3):
            blocks = self.chain(e["first_block"], path)
            need = -(-e["size"] // self.bs)
            if len(blocks) != need:
                self.error(f"{path}: size {e['size']} needs {need} block(s), "
                           f"but the chain has {len(blocks)} (rule 6)")
            if t == 3 and not 1 <= e["size"] <= SYMLINK_MAX:
                self.error(f"{path}: symlink target length {e['size']} is not 1 to {SYMLINK_MAX}")
            if blocks and len(blocks) == need:
                used = e["size"] - (need - 1) * self.bs
                if any(self.block(blocks[-1])[used:]):
                    self.error(f"{path}: bytes past the end of the file are not zero (rule 9)")
            self.files[path] = (t, e, blocks)
        else:
            if e["first_block"] != 0 or e["size"] != 0:
                self.error(f"{path}: a {TYPE_NAMES.get(t, 'file')} must have first_block 0 "
                           f"and size 0 (rule 6)")
            if t in (6, 7) and (e["major"] or e["minor"]):
                self.error(f"{path}: only devices may have major/minor numbers")
            self.files[path] = (t, e, [])

    def contents(self, path):
        t, e, blocks = self.files[path]
        return b"".join(self.block(b) for b in blocks)[:e["size"]]


def main():
    parser = argparse.ArgumentParser(description="Check an MZFAT image against MZFAT.adoc.")
    parser.add_argument("image", help="the MZFAT image file")
    parser.add_argument("--list", action="store_true", help="list every file in the image")
    parser.add_argument("--extract", metavar="PATH",
                        help="write the contents of the file at PATH to standard output")
    args = parser.parse_args()

    try:
        with open(args.image, "rb") as f:
            checker = Checker(f.read())
        checker.check()
    except OSError as e:
        print(f"mzcheck: {e}", file=sys.stderr)
        return 2
    except Fatal as e:
        print(f"mzcheck: {args.image}: {e}", file=sys.stderr)
        return 2

    if args.extract:
        if args.extract not in checker.files:
            print(f"mzcheck: {args.extract}: no such file", file=sys.stderr)
            return 2
        t, e, _ = checker.files[args.extract]
        if t not in (1, 3):
            print(f"mzcheck: {args.extract}: not a regular file or symlink", file=sys.stderr)
            return 2
        sys.stdout.buffer.write(checker.contents(args.extract))
        return 1 if checker.errors else 0

    if args.list:
        for path in sorted(checker.files):
            t, e, blocks = checker.files[path]
            line = f"{TYPE_NAMES[t]:<12} {e['mode']:04o} {e['uid']:>5}:{e['gid']:<5} {path}"
            if t == 1:
                line += f"  ({e['size']} bytes, blocks {blocks})"
            elif t == 2:
                line += f"  (blocks {blocks})"
            elif t == 3:
                line += " -> " + checker.contents(path).decode("utf-8", errors="replace")
            elif t in (4, 5):
                line += f"  (device {e['major']}, {e['minor']})"
            print(line)

    print(f"{args.image}: block_size={checker.bs} total_blocks={checker.total} "
          f"fat_blocks={checker.fat_blocks} free_blocks={checker.free} "
          f"files={len(checker.files)}")
    if checker.errors:
        for message in checker.errors:
            print(f"  ERROR: {message}")
        print(f"{len(checker.errors)} error(s) found.")
        return 1
    print("No errors found.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
