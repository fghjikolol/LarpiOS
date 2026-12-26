#!/usr/bin/env python3
"""Put rebuilt xnuhost, ikernel, oneios-tool, the settings list, the switch script and liboneios-appleid.dylib into the official runtime package.
Every other file stays byte for byte.

  s25-package.py OFFICIAL.tar.zst NEW_DIR VERSION COMMIT OUT.tar.zst

NEW_DIR/jb.tar.gz (Sileo) is added as jailbreak/jb.tar.gz.
"""
import hashlib, io, json, re, struct, subprocess, sys, tarfile, zlib

OFFICIAL = "ca9a050d712f346a3751b54aa94900758e4fe9c4948c0446226c42e6bba6e9f1"  # v0.1.120
SWAP = ("bin/xnuhost", "bin/ikernel", "bin/oneios-tool")
ADDONS = ("kernel/gpuaddon", "kernel/24A446/gpuaddon", "kernel/24C69/gpuaddon")
SHIM = "addons/liboneios-appleid.dylib"
SCRIPT = "scripts/oneios_switch.sh"  # the case steps
JAILBREAK = "jailbreak/jb.tar.gz"  # new in the package
CATALOG = "lib/switches.json"  # what the app's Switches screen shows


def unpack(path):
    data = subprocess.run(["zstd", "-dc", "--long=27", path], check=True, stdout=subprocess.PIPE).stdout
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        return [(m, tar.extractfile(m).read() if m.isfile() else None) for m in tar.getmembers()]


def check(members):
    files = {m.name: (m, body) for m, body in members if body is not None}
    manifest = json.loads(files["runtime.json"][1])
    listed = {f["path"]: f for f in manifest["files"]}
    assert set(listed) == set(files) - {"runtime.json"}, "file list differs"
    for path, f in listed.items():
        member, body = files[path]
        assert (len(body), hashlib.sha256(body).hexdigest()) == (f["size"], f["sha256"]), path
        assert member.mode == int(f.get("mode", "0644"), 8), path
    return manifest, files


def cdhash(macho):
    """The CDHash of a thin arm64e Mach-O: the first 20 bytes of its SHA-256 CodeDirectory's SHA-256."""
    magic, cpu, _, kind, ncmds = struct.unpack_from("<5I", macho)
    assert (magic, cpu, kind) == (0xFEEDFACF, 0x0100000C, 6), "not a thin arm64 dylib"
    at = 32
    for _ in range(ncmds):
        cmd, size = struct.unpack_from("<2I", macho, at)
        if cmd == 0x1D:
            off, length = struct.unpack_from("<2I", macho, at + 8)
            sig = macho[off:off + length]
            found = []
            for i in range(struct.unpack_from(">I", sig, 8)[0]):
                o = struct.unpack_from(">2I", sig, 12 + 8 * i)[1]
                blob_magic, blob_len = struct.unpack_from(">2I", sig, o)
                if blob_magic == 0xFADE0C02 and sig[o + 37] == 2:
                    found.append(hashlib.sha256(sig[o:o + blob_len]).hexdigest()[:40])
            assert len(found) == 1, "not one SHA-256 CodeDirectory"
            return found[0]
        at += size
    raise AssertionError("not signed")


def addon(blob):
    """The files of an NGPUADD2 add-on as [name, mode, bytes, packed bytes]."""
    magic, count, _, total = struct.unpack_from("<8sIIQ", blob)
    assert magic == b"NGPUADD2" and total == len(blob)
    at, files = 24, []
    for _ in range(count):
        name_len, mode, size, packed_len = struct.unpack_from("<IIQQ", blob, at)
        at += 24
        name = blob[at:at + name_len - 1].decode()
        at += (name_len + 7) & ~7
        packed = blob[at:at + packed_len]
        at += (packed_len + 7) & ~7
        body = zlib.decompress(packed)
        assert len(body) == size, name
        files.append([name, mode, body, packed])
    assert at == len(blob)
    return files


def pack(files):
    out = b""
    for name, mode, body, packed in files:
        encoded = name.encode() + b"\0"
        out += struct.pack("<IIQQ", len(encoded), mode, len(body), len(packed))
        out += encoded + b"\0" * (-len(encoded) % 8) + packed + b"\0" * (-len(packed) % 8)
    return struct.pack("<8sIIQ", b"NGPUADD2", len(files), 0, 24 + len(out)) + out


def words(body):
    return set(re.findall(rb"[A-Za-z_][A-Za-z0-9_./-]{9,60}", body))


def main():
    source, new_dir, version, commit, out = sys.argv[1:]
    with open(source, "rb") as f:
        assert hashlib.file_digest(f, "sha256").hexdigest() == OFFICIAL, "not the official package"
    members = unpack(source)
    manifest, old = check(members)
    fresh = {}
    for path in SWAP:
        body = open(f"{new_dir}/{path.rsplit('/', 1)[1]}", "rb").read()
        before = old[path][1]
        # The same kind of program for the same CPU, and about the same size: a build without a part would shrink.
        assert body[:20] == before[:20], f"{path}: another ELF kind"
        assert 0.9 < len(body) / len(before) < 1.1, f"{path}: {len(before)} -> {len(body)} bytes"
        print(f"::notice::{path} {len(before)} -> {len(body)} bytes {hashlib.sha256(body).hexdigest()}")
        # What the official program names and this one does not. Paths of the compiler and crates differ by build.
        # Mangled Rust symbols (Nt, INt) differ by crate hash.
        gone = sorted(w.decode() for w in words(before) if w not in body and not re.search(rb"rust|cargo|/src/|\.rs|Nt|_ZN|Cs[a-z0-9]", w))
        print(f"::notice::{path}: {len(words(before))} words, {len(gone)} not in the new one: {' '.join(gone)[:3000]}")
        fresh[path] = body
    body = open(f"{new_dir}/switches.json", "rb").read()
    before, after = (json.loads(b) for b in (old[CATALOG][1], body))
    added = [s for s in after["switches"] if s not in before["switches"]]
    print("::notice::settings added or changed:", json.dumps(added))
    ours = ('"cell-slot"', '"s25-case-cpu-cap"', '"ikernel-jailbreak"', '"ikernel-tweaks"')
    assert len(added) == 4 and all(any(k in json.dumps(s) for s in added) for k in ours), "not only our settings"
    kept = [s for s in before["switches"] if '"s25-case-cpu-cap"' not in json.dumps(s)]
    assert [s for s in after["switches"] if s not in added] == kept, "another setting changed"
    fresh[CATALOG] = body
    fresh[SCRIPT] = open(f"{new_dir}/oneios_switch.sh", "rb").read()
    assert fresh[SCRIPT].startswith(b"#!/system/bin/sh") and b"s25_gpu_step" in fresh[SCRIPT], "not the new switch script"
    shim = open(f"{new_dir}/liboneios-appleid.dylib", "rb").read()
    new_hash = cdhash(shim)
    for path in ADDONS:
        files = addon(old[path][1])
        assert pack(files) == old[path][1], f"{path}: not packed again byte for byte"
        [entry] = [f for f in files if f[0] == SHIM]
        old_hash = cdhash(entry[2])
        assert shim[:12] == entry[2][:12], "another CPU than the official shim"
        print(f"::notice::{path} {SHIM}: {len(entry[2])} -> {len(shim)} bytes, {old_hash} -> {new_hash}")
        entry[2:] = [shim, zlib.compress(shim, 9)]
        fresh[path] = pack(files)
        lines = old[path + ".cdhashes"][1].decode()
        assert lines.count(f"{old_hash} {SHIM}\n") == 1, "the hash list differs"
        fresh[path + ".cdhashes"] = lines.replace(old_hash, new_hash).encode()
    for f in manifest["files"]:
        if f["path"] in fresh:
            body = fresh[f["path"]]
            f["size"], f["sha256"] = len(body), hashlib.sha256(body).hexdigest()
    sileo = open(f"{new_dir}/jb.tar.gz", "rb").read()
    assert sileo[:2] == b"\x1f\x8b" and JAILBREAK not in old and 20 << 20 < len(sileo) < 80 << 20, "not the jailbreak archive"
    fresh[JAILBREAK] = sileo
    manifest["files"].append({**{k: v for k, v in manifest["files"][0].items() if k == "mode"},
                              "path": JAILBREAK, "size": len(sileo), "sha256": hashlib.sha256(sileo).hexdigest(), "mode": "0644"})
    manifest["files"].sort(key=lambda f: f["path"])
    manifest["version"] = version
    manifest["git"] = {"commit": commit, "dirty": False}
    fresh["runtime.json"] = (json.dumps(manifest, indent=2) + "\n").encode()
    packed = io.BytesIO()
    with tarfile.open(fileobj=packed, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for member, body in members:
            body = fresh.get(member.name, body)
            if body is not None:
                member.size = len(body)
            tar.addfile(member, None if body is None else io.BytesIO(body))
        extra = tarfile.TarInfo(JAILBREAK)
        extra.mode, extra.size, extra.mtime = 0o644, len(sileo), members[0][0].mtime
        tar.addfile(extra, io.BytesIO(sileo))
    subprocess.run(["zstd", "-q", "-f", "-19", "--long=27", "-T0", "-o", out], input=packed.getvalue(), check=True)
    result, files = check(unpack(out))
    assert set(files) - set(old) == {JAILBREAK}
    changed = sorted(p for p in old if files[p][1] != old[p][1])
    assert changed == sorted([*SWAP, CATALOG, SCRIPT, *ADDONS, *(a + ".cdhashes" for a in ADDONS), "runtime.json"]) and len(files) == len(old) + 1, changed
    digest = hashlib.sha256(open(out, "rb").read()).hexdigest()
    print(f"::notice::{out.rsplit('/', 1)[-1]} {result['version']}: {len(files)} files, changed {changed}, added {JAILBREAK} ({len(sileo)} bytes), sha256 {digest}")


main()
