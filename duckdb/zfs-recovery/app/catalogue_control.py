"""Run the pinned DuckDB catalogue oracle controls in an isolated tools image."""

import ast
from pathlib import Path
import unittest

import duckdb


SOURCE = Path(__file__).with_name("archive_guest.py")
# The helper is a CLI. Execute its actual definitions without parsing CLI args
# or opening a verification clone; the fixtures below use only :memory:.
functions = [
    node
    for node in ast.parse(SOURCE.read_text()).body
    if isinstance(node, ast.FunctionDef)
    and node.name in {"catalogue_metadata", "require_known_catalogue"}
]
assert len(functions) == 2
namespace = {"duckdb": duckdb}
module = ast.Module(body=functions, type_ignores=[])
exec(compile(module, str(SOURCE), "exec"), namespace)
catalogue_metadata = namespace["catalogue_metadata"]
require_known_catalogue = namespace["require_known_catalogue"]


class CatalogueControls(unittest.TestCase):
    def setUp(self):
        self.assertEqual(duckdb.__version__, "1.5.5")
        self.connection = duckdb.connect(":memory:")
        self.addCleanup(self.connection.close)

    def test_empty_bootstrap(self):
        value = catalogue_metadata(self.connection)
        self.assertTrue(value["empty"])
        require_known_catalogue(value)
        self.assertEqual(
            set(value),
            {
                "format", "database", "schemas", "tables", "views",
                "sequences", "functions", "types", "empty",
            },
        )

    def test_main_table_preserves_existing_workload(self):
        self.connection.execute("CREATE TABLE events(event_id BIGINT)")
        value = catalogue_metadata(self.connection)
        self.assertFalse(value["empty"])
        self.assertEqual(value["tables"], [["main", "events"]])
        require_known_catalogue(value)

    def test_non_main_table_and_view_refuse(self):
        for statement in (
            "CREATE SCHEMA other; CREATE TABLE other.t(i INTEGER)",
            "CREATE VIEW v AS SELECT 1 AS i",
        ):
            with self.subTest(statement=statement), duckdb.connect(
                ":memory:"
            ) as connection:
                connection.execute(statement)
                value = catalogue_metadata(connection)
                self.assertFalse(value["empty"])
                with self.assertRaises(RuntimeError):
                    require_known_catalogue(value)

    def test_non_table_catalogue_objects_refuse(self):
        for statement in (
            "CREATE SCHEMA other",
            "CREATE SEQUENCE example_seq",
            "CREATE MACRO example_macro(x) AS x+1",
            "CREATE TYPE example_enum AS ENUM ('a','b')",
        ):
            with self.subTest(statement=statement), duckdb.connect(
                ":memory:"
            ) as connection:
                connection.execute(statement)
                value = catalogue_metadata(connection)
                self.assertFalse(value["empty"])
                with self.assertRaises(RuntimeError):
                    require_known_catalogue(value)


if __name__ == "__main__":
    unittest.main(verbosity=2)
