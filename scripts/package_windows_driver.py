"""Prepare an unsigned AstraRoute x64 CAB for attestation signing in Partner Center."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def package(build, output, kits):
    build, output = build.resolve(), output.resolve()
    if output.exists():
        raise FileExistsError(output)
    versions = sorted((p for p in (kits / "Tools").glob("10.*")
                       if all(n.isdigit() for n in p.name.split("."))),
                      key=lambda p: tuple(map(int, p.name.split("."))), reverse=True)
    version = next((p.name for p in versions if (p / "x64/infverif.exe").exists()), None)
    if not version:
        raise FileNotFoundError("Windows x64 WDK tools were not found")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        work = Path(tmp)
        source = work / "source"
        source.mkdir()
        names = ("AstraRoute.inf", "AstraRoute.sys", "AstraRoute.cat", "AstraRoute.pdb")
        for name in names:
            folder = build if name.endswith(".pdb") else build / "AstraRoute"
            shutil.copyfile(folder / name, source / name)

        subprocess.run([kits / "Tools" / version / "x64/infverif.exe", "/h", "AstraRoute.inf"],
                       cwd=source, check=True)
        api_xml = kits / "build" / version / "universalDDIs/x64/UniversalDDIs.xml"
        subprocess.run([kits / "bin" / version / "x64/apivalidator.exe", "-BinaryPath:AstraRoute.sys",
                        f"-SupportedApiXmlFiles:{api_xml}", "-StrictCompliance:true"], cwd=source, check=True)
        subprocess.run([kits / "Debuggers/x64/symchk.exe", "AstraRoute.sys", "/s", str(source)],
                       cwd=source, check=True)

        header = [".OPTION EXPLICIT", ".Set CabinetNameTemplate=AstraRoute.cab",
                  ".Set DiskDirectory1=.", ".Set Cabinet=on", ".Set Compress=on",
                  ".Set CompressionType=MSZIP", ".Set MaxDiskSize=0", ".Set DestinationDir=AstraRoute"]
        (work / "package.ddf").write_text("\n".join(header + [f'source\\{n}' for n in names]) + "\n",
                                         encoding="ascii")
        system = Path(os.environ["SystemRoot"]) / "System32"
        subprocess.run([system / "makecab.exe", "/F", "package.ddf"], cwd=work, check=True)
        extracted = work / "extracted"
        extracted.mkdir()
        cabinet = work / "AstraRoute.cab"
        subprocess.run([system / "expand.exe", "-F:*", cabinet, extracted], cwd=work, check=True)
        members = {f.relative_to(extracted) for f in extracted.rglob("*") if f.is_file()}
        if members != {Path("AstraRoute") / n for n in names}:
            raise ValueError(f"unexpected cabinet members: {members}")
        for member in members:
            if (extracted / member).read_bytes() != (source / member.name).read_bytes():
                raise ValueError(f"cabinet round-trip failed for {member}")
        # On Windows rename fails if another invocation has already published this path.
        cabinet.rename(output)
    print(f"{hashlib.sha256(output.read_bytes()).hexdigest()}  {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, required=True, help="WDK output containing AstraRoute.pdb and the AstraRoute package directory")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--kits-root", type=Path, default=Path(os.environ.get("ProgramFiles(x86)", "")) / "Windows Kits/10")
    args = parser.parse_args()
    package(args.build_dir, args.output, args.kits_root.resolve())
