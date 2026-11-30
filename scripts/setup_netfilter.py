"""Stage a supplied x64 NetFilter SDK DLL and optionally register its Windows driver."""
import argparse
import ctypes
import filecmp
import os
from pathlib import Path
import shutil
import struct
import tempfile


def check_x64(path):
    with path.open("rb") as image:
        if image.read(2) == b"MZ":
            image.seek(60)
            offset = int.from_bytes(image.read(4), "little")
            image.seek(offset)
            if image.read(6) == b"PE\0\0\x64\x86":
                return
    raise ValueError(f"expected an x64 Windows binary: {path}")


def stage(source, destination):
    # On Windows rename publishes a complete file and refuses to replace an existing one.
    with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as output:
        pending = Path(output.name)
    try:
        shutil.copyfile(source, pending)
        try:
            pending.rename(destination)
        except FileExistsError:
            if not filecmp.cmp(pending, destination, shallow=False):
                raise FileExistsError(f"existing file differs; leaving it in place: {destination}") from None
    finally:
        pending.unlink(missing_ok=True)


def install_driver(driver, dll):
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Services\netfilter2"):
            print("Using existing netfilter2 service. Check its status with sc.exe query netfilter2.")
            return
    except FileNotFoundError:
        pass
    if struct.calcsize("P") != 8 or not ctypes.windll.shell32.IsUserAnAdmin():
        raise PermissionError("installing netfilter2 requires an elevated 64-bit Python process")
    check_x64(driver)
    api = ctypes.CDLL(str(dll), winmode=0x800, use_last_error=True)  # LOAD_LIBRARY_SEARCH_SYSTEM32
    register = api.nf_registerDriver
    register.argtypes = [ctypes.c_char_p]
    register.restype = ctypes.c_int
    system = Path(os.environ["SystemRoot"]) / "System32" / "drivers" / "netfilter2.sys"
    stage(driver, system)
    status = register(b"netfilter2")
    if status:
        raise OSError(f"nf_registerDriver returned {status} (Windows error {ctypes.get_last_error()})")
    print("Registered and started netfilter2.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", type=Path, required=True, help="compatible 64-bit nfapi.dll")
    parser.add_argument("--bin-dir", type=Path, required=True, help="directory containing the client or test executable")
    parser.add_argument("--install-driver", type=Path, metavar="SIGNED_SYS",
                        help="also install and start the driver if the netfilter2 service is absent")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("requires Windows")
    check_x64(args.dll)
    dll = args.bin_dir.resolve() / "nfapi.dll"
    stage(args.dll, dll)
    print(f"Prepared {dll}")
    if args.install_driver:
        install_driver(args.install_driver, args.dll.resolve())


if __name__ == "__main__":
    main()
