"""Release integrity checks shared by archive scenarios, independent of the builder."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from .platform import executable
from .processes import process, wait_socket


def verify_manifest(root, role):
    root = Path(root)
    manifest = json.loads((root / 'manifest.json').read_text(encoding='utf-8'))
    assert manifest['schema_version'] == 1 and manifest['release_id']
    assert manifest['role'] == role
    entries = manifest['files']
    names = [entry['path'] for entry in entries]
    assert len(names) == len(set(names)), 'Duplicate manifest file'
    actual = {p.name for p in root.iterdir() if p.name != 'manifest.json'}
    assert set(names) == actual, 'Manifest does not exactly cover archive'
    for entry in entries:
        assert entry['path'] == Path(entry['path']).name and entry['path'] not in ('.', '..')
        path = root / entry['path']
        assert path.is_file() and not path.is_symlink()
        digest = hashlib.sha256()
        with path.open('rb') as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b''):
                digest.update(block)
        assert path.stat().st_size == entry['size'] and digest.hexdigest() == entry['sha256']
    return manifest


def verify_legacy_manager(root, tui_name):
    # A short state path keeps Unix-domain sockets within macOS limits.
    with tempfile.TemporaryDirectory(prefix='astra-mgr-', dir=None if os.name == 'nt' else '/tmp') as temp:
        directory = Path(temp)
        config = directory / 'legacy-manager.toml'
        source = (
            'role="agent"\n[storage]\nstate_dir="state"\nconfig_dir="config"\n'
            f'bin_dir={json.dumps(str(root), ensure_ascii=False)}\n'
            '[upstream]\nenabled=false\nagent_id="package-node"\nname="Node"\n'
            '[web]\nenabled=false\n[limits]\nupload_bytes=1024\n'
        )
        config.write_text(source, encoding='utf-8')
        original = config.read_bytes()
        command = [str(root / executable(tui_name)), '--manager', '--config', str(config)]
        endpoint = directory / 'state/management.sock'
        with process(command, directory, 'manager') as (child, log):
            wait_socket(endpoint, child, log, timeout=20)
            subprocess.run([*command, '--shutdown'], check=True, cwd=directory, timeout=15)
            assert child.wait(timeout=5) == 0, log.read_text()
        assert config.read_bytes() == original
        assert not endpoint.exists(), 'Manager left a stale socket'
