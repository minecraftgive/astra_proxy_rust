"""Terminal build form and actual target-width validation without compiling Rust."""
import contextlib
import importlib.util
import io
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location('astra_build_form_cli', SCRIPTS / 'build.py')
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


class BuildFormTests(unittest.TestCase):
    def run_form(self, args, answers, *, terminal=True):
        output = io.StringIO()
        with patch.object(sys.stdin, 'isatty', return_value=terminal), \
             patch.object(sys.stdout, 'isatty', return_value=terminal), \
             patch('builtins.input', side_effect=answers) as prompt, \
             contextlib.redirect_stdout(output):
            # redirect_stdout replaces the stream whose TTY status the form reads.
            with patch.object(output, 'isatty', return_value=terminal):
                build.interactive_options(args)
        return output.getvalue(), prompt

    def test_defaults_to_release_client_without_packaging(self):
        args = build.argument_parser().parse_args([])
        self.assertEqual((args.profile, args.role, args.package, args.timings), ('release', 'client', False, False))

    def test_edits_profile_role_and_package_fields(self):
        args = build.argument_parser().parse_args([])
        output, _ = self.run_form(args, ['1', '3', '2', 'server', '3', 'yes', 'b'])
        self.assertEqual((args.profile, args.role, args.package), ('both', 'server', True))
        self.assertIn('Cargo profiles: release', output)
        self.assertIn('Cargo profiles: dev, release', output)

    def test_invalid_input_retries_and_blank_keeps_prefilled_values(self):
        args = build.argument_parser().parse_args(['--profile', 'debug', '--role', 'server'])
        output, prompt = self.run_form(args, ['', 'unknown', '1', '99', '', 'build'])
        self.assertEqual((args.profile, args.role), ('debug', 'server'))
        self.assertEqual(prompt.call_count, 6)
        self.assertIn('Enter a field number', output)
        self.assertIn('Invalid choice', output)

    def test_unavailable_options_were_removed(self):
        for argv in (['--role', 'controller'], ['--role', 'web'], ['--arch', '64bits'], ['--mode', 'runtime']):
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                build.argument_parser().parse_args(argv)
            self.assertEqual(error.exception.code, 2)

    def test_cancel_at_top_level_or_field_does_not_start_build(self):
        for answers, exit_code in [(['q'], 0), (['1', 'cancel'], 0),
                                   ([EOFError()], 0), ([KeyboardInterrupt()], 130)]:
            with self.subTest(answers=answers):
                args = build.argument_parser().parse_args([])
                with self.assertRaises(SystemExit) as error:
                    self.run_form(args, answers)
                self.assertEqual(error.exception.code, exit_code)

    def test_non_terminal_skips_form_unless_explicitly_requested(self):
        args = build.argument_parser().parse_args([])
        output, prompt = self.run_form(args, [], terminal=False)
        prompt.assert_not_called()
        self.assertEqual(output, '')
        args = build.argument_parser().parse_args(['--interactive'])
        output, prompt = self.run_form(args, ['b'], terminal=False)
        prompt.assert_called_once()
        self.assertIn('Astra build form', output)

    def test_interaction_switches_are_mutually_exclusive(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
            build.argument_parser().parse_args(['--interactive', '--non-interactive'])
        self.assertEqual(error.exception.code, 2)


if __name__ == '__main__':
    unittest.main()
