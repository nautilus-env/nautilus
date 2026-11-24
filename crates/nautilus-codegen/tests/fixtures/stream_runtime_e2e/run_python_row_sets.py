from pyclient._internal.codec import first_model_of, models_of, scalar_cells
from pyclient._internal.protocol import merge_row_sets, result_rows
from pyclient.errors.errors import ProtocolError

WIRE = (("id", "notes__id", "id"), ("body", "notes__body", "body"), ("author_id", "notes__author_id", "authorId"))

cells, carried = scalar_cells({"notes__id": 0, "notes__body": 1, "notes__author_id": 2}, WIRE)
assert cells([7, "x", 3]) == (7, "x", 3) and carried == {"id", "body", "author_id"}
cells, carried = scalar_cells({"id": 1, "authorId": 0}, WIRE)
assert cells([3, 7]) == (7, None, 3) and carried == {"id", "author_id"}, carried
cells, carried = scalar_cells({"notes__id": 0}, WIRE[:1])
assert cells([5]) == (5,) and carried == {"id"}

header = ["notes__id", {"name": "tags_json", "many": True, "columns": ["label"]}]
chunks = [
    {"columns": header, "rows": [[1, []], [2, [["a"]]]]},
    {"columns": header, "rows": [[3, None]]},
    {"columns": [], "rows": []},
]
assert merge_row_sets(chunks) == {"columns": header, "rows": [[1, []], [2, [["a"]]], [3, None]]}
assert merge_row_sets([{"columns": [], "rows": []}]) == {"columns": [], "rows": []}
assert merge_row_sets([{"columns": header, "rows": [[1, []]]}, {"count": 1, "columns": header, "rows": [[2, []]]}]) == {
    "count": 1,
    "columns": header,
    "rows": [[1, []], [2, []]],
}
try:
    merge_row_sets([{"columns": ["notes__id"], "rows": [[1]]}, {"columns": ["notes__body"], "rows": [["x"]]}])
except ProtocolError:
    pass
else:
    raise AssertionError("chunks naming different columns must not merge")

assert result_rows(chunks[0]) == [{"notes__id": 1, "tags_json": []}, {"notes__id": 2, "tags_json": [{"label": "a"}]}]
assert result_rows({"count": 3}) == [] and result_rows(None) == []


def reader(columns):
    assert columns == ["notes__id"]
    return lambda row: ("note", row[0])


assert models_of({"columns": ["notes__id"], "rows": [[1], [2]]}, reader) == [("note", 1), ("note", 2)]
assert models_of({"columns": [], "rows": []}, reader) == [] and models_of({"count": 0}, reader) == []
assert first_model_of({"columns": ["notes__id"], "rows": [[4], [5]]}, reader) == ("note", 4)
assert first_model_of({"columns": ["notes__id"], "rows": []}, reader) is None
assert first_model_of({"columns": [], "rows": []}, reader) is None
print("row_sets=ok")
