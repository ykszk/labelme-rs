import unittest
from pathlib import Path

import lmrspy

JSON_PATH = Path(__file__).parent / '../../lmrs/tests/test.json'


class TestStringMethods(unittest.TestCase):

    def test_validation(self):
        json_path = str(JSON_PATH)
        rules = ['TL==1', 'TL>0']
        flags = []
        ignores = []
        validator = lmrspy.Validator(rules, flags, ignores)
        self.assertTrue(validator.validate_json(json_path))

        rules = ['TL==1', 'TL>0']
        validator = lmrspy.Validator(rules, flags, ['f1'])
        self.assertFalse(validator.validate_json(json_path))

        rules = ['TL==2']
        validator = lmrspy.Validator(rules, flags, ignores)
        with self.assertRaises(ValueError):
            validator.validate_json(json_path)

    def test_validate_json_file(self):
        validator = lmrspy.Validator(['TL==1'], [], [])
        self.assertTrue(validator.validate_json_file(JSON_PATH))
        self.assertTrue(validator.validate_json_file(str(JSON_PATH)))

    def test_validate_jsons(self):
        validator = lmrspy.Validator(['TL==1'], [], [])
        self.assertTrue(validator.validate_jsons(JSON_PATH.read_text()))

    def test_invalid_rule(self):
        with self.assertRaises(ValueError):
            lmrspy.Validator(['a = b'], [], [])


if __name__ == '__main__':
    unittest.main()
