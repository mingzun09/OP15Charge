#!/usr/bin/env python3
"""Packaging & version-sync checks for OP15Charge."""
import json
from pathlib import Path
import re
import struct
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import build  # noqa: E402


class PackagingTests(unittest.TestCase):
    def test_version_sync_across_all_metadata(self):
        v, c = build.version()
        build.check_version_sync(str(ROOT), v, c)
        upd = json.loads((ROOT / 'update.json').read_text(encoding='utf-8'))
        mod_upd = json.loads((ROOT / 'module/update.json').read_text(encoding='utf-8'))
        self.assertEqual(upd['version'], v)
        self.assertEqual(str(upd['versionCode']), c)
        self.assertEqual(mod_upd, upd)
        prop = (ROOT / 'module/module.prop').read_text(encoding='utf-8')
        self.assertIn('updateJson=https://raw.githubusercontent.com/mingzun09/OP15Charge/main/update.json', prop)

    def test_elf_validation_rules(self):
        bad = b'\x7fELF\x02\x01' + b'\x00' * 12 + struct.pack('<H', 62) + b'\x00' * 44
        with self.assertRaises(SystemExit):
            build.validate('bin/op15chg', bad)
        # Dynamic PT_INTERP rejected
        hdr = bytearray(64 + 56)
        hdr[0:6] = b'\x7fELF\x02\x01'
        struct.pack_into('<H', hdr, 18, 183)
        struct.pack_into('<Q', hdr, 32, 64)
        struct.pack_into('<HH', hdr, 54, 56, 1)
        struct.pack_into('<I', hdr, 64, 3)
        with self.assertRaises(SystemExit):
            build.validate('bin/op15chg', bytes(hdr))

    def test_clean_module_layout(self):
        for rel in ('module.prop', 'update.json', 'customize.sh', 'service.sh', 'uninstall.sh', 'action.sh',
                    'bin/ctl.sh', 'bin/cvchg.ko', 'bin/uvctl.ko', 'etc/config.ini',
                    'webroot/index.html', 'webroot/style.css', 'webroot/app.js', 'webroot/unlock.js'):
            self.assertTrue((ROOT / 'module' / rel).is_file(), rel)
        html = (ROOT / 'module/webroot/index.html').read_text(encoding='utf-8')
        self.assertNotIn('innerHTML', (ROOT / 'module/webroot/app.js').read_text(encoding='utf-8'))
        self.assertNotIn('innerHTML', (ROOT / 'module/webroot/unlock.js').read_text(encoding='utf-8'))
        self.assertIn('id="tab-unlock"', html)
        self.assertIn('id="ulModeBDialog"', html)
        self.assertTrue(re.search(r'<dialog\b', html))


if __name__ == '__main__':
    unittest.main(verbosity=2)
