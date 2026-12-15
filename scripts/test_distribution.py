"""Offline, in-memory distribution fixtures. No builds, credentials, Apple tools or app launches."""

import importlib.util
import json
import os
from pathlib import Path
import plistlib
import subprocess
import unittest
from unittest.mock import Mock, patch

os.environ['TABRIPPLE_TEAM_ID'] = 'TEAM123456'  # fake team id for the offline fixtures
spec = importlib.util.spec_from_file_location('distribution', Path(__file__).with_name('distribution.py'))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

APP = Path('/fixture/TabRipple Desktop.app')
HASH = 'a' * 40
SIGNATURE = f'''Identifier={gate.IDENTIFIER}
CodeDirectory v=20500 size=110 flags=0x10000(runtime) hashes=2+3
CDHash={HASH}
Authority=Developer ID Application: Fixture ({gate.TEAM})
Timestamp=Dec 1, 2026
TeamIdentifier={gate.TEAM}'''
MACH = '''Load command 11
      cmd LC_BUILD_VERSION
  cmdsize 32
 platform 1
    minos 13.0
      sdk 27.0'''


def plist(path):
    return plistlib.dumps(dict(CFBundleExecutable=path.parents[1].stem, CFBundleIdentifier=gate.IDENTIFIER,
                               CFBundleVersion='12', LSMinimumSystemVersion='13.0', TabRippleDistribution=True))


class Distribution(unittest.TestCase):
    def setUp(self):
        self.outputs = {'-dvvv': SIGNATURE, '-archs': 'arm64', '-arch': MACH,
                        '--assess': 'Fixture: accepted\nsource=Notarized Developer ID\n'}
        self.fail = None
        self.smoke = dict(cdhash=HASH, clean_mac_without_developer_key=True, downloaded_first_launch=True,
                          standard_protection=True, threat_list_initialized=True, official_phishing_test_warning=True,
                          updated_from=11, profile_restored_after_update=True)
        mock = patch.object(subprocess, 'run', side_effect=self.command)
        self.run_command = mock.start()
        self.addCleanup(mock.stop)

    def command(self, args, **kwargs):
        return subprocess.CompletedProcess(args, int(self.fail in args), stdout=self.outputs.get(args[1], ''))

    def test_real_gate_stops_before_apple_tools(self):
        for value in ('12', '--help', ''):
            with patch.object(gate.sys, 'argv', ['distribution.py', 'preflight', '--', value]):
                with self.assertRaisesRegex(gate.Blocked, 'no approved distribution provider'):
                    gate.main()
        with self.assertRaisesRegex(gate.Blocked, 'no approved distribution provider'):
            gate.verify(APP, HASH, 11, Mock())
        self.run_command.assert_not_called()

    @patch.object(Path, 'resolve', lambda path: path)
    @patch.object(Path, 'is_file', return_value=True)
    @patch.object(Path, 'exists', return_value=False)
    @patch.object(Path, 'rglob', return_value=[APP / 'Contents/Frameworks/fixture.dylib'])
    @patch.object(Path, 'read_bytes', plist)
    def test_bundle(self, *mocks):
        self.assertEqual(gate.check_bundle(APP), (12, HASH))
        self.assertEqual(sum(call.args[0][1] == '-arch' for call in self.run_command.call_args_list), 9)
        with self.assertRaises(gate.Blocked):
            gate.check_bundle(APP, '11')
        self.outputs['-dvvv'] = SIGNATURE.replace(gate.TEAM, 'OTHER')
        with self.assertRaises(gate.Blocked):
            gate.check_bundle(APP)
        self.outputs['-dvvv'] = SIGNATURE
        self.fail = '--strict'
        with self.assertRaises(gate.Blocked):
            gate.check_bundle(APP)

    def test_missing_wrong_platform_and_too_new_minimum(self):
        for output in ('', MACH.replace('platform 1', 'platform 2'), MACH.replace('13.0', '13.0.1')):
            self.outputs['-arch'] = output
            with self.assertRaises(gate.Blocked):
                gate.check_minos(APP)

    def test_all_apple_checks_are_required(self):
        gate.check_apple(APP)
        for self.fail in ('--check-notarization', 'validate', '--assess'):
            with self.assertRaises(gate.Blocked):
                gate.check_apple(APP)
        self.fail = None
        self.outputs['--assess'] = 'accepted\nsource=Unnotarized Developer ID'
        with self.assertRaises(gate.Blocked):
            gate.check_apple(APP)

    @patch.object(gate, 'require_provider', return_value=None)
    @patch.object(gate, 'check_bundle', return_value=(12, HASH))
    def test_update_and_clean_machine_evidence(self, *mocks):
        smoke = Mock()
        smoke.read_text.return_value = json.dumps(self.smoke)
        gate.verify(APP, HASH, 11, smoke)
        for digest, previous in [('b' * 40, 11), (HASH, 12), (HASH, 13), (HASH, 10), (HASH, -1)]:
            with self.assertRaises(gate.Blocked):
                gate.verify(APP, digest, previous, smoke)
        for key in self.smoke:
            with self.subTest(key=key), self.assertRaises(gate.Blocked):
                gate.check_smoke({**self.smoke, key: False}, HASH, 11)


if __name__ == '__main__':
    unittest.main()
