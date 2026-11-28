import pathlib
import struct

TYPE_WIDTHS = {2: 1, 3: 2, 4: 4, 12: 8}


def shorts(tag, *values):
    return (tag, 3, struct.pack(f"<{len(values)}H", *values))


def longs(tag, *values):
    return (tag, 4, struct.pack(f"<{len(values)}I", *values))


def doubles(tag, *values):
    return (tag, 12, struct.pack(f"<{len(values)}d", *values))


def ascii(tag, text):
    return (tag, 2, text.encode() + b"\0")


def even(length):
    return length + length % 2


def ifd_bytes(start, entries, strip, next_ifd_offset):
    # tiff ifds list StripOffsets (273) and StripByteCounts (279) with the other tags in ascending order
    entries = sorted(entries + [longs(273, 0), longs(279, len(strip))], key=lambda entry: entry[0])
    values_at = start + 2 + 12 * len(entries) + 4
    strip_at = values_at + sum(even(len(value)) for _, _, value in entries if len(value) > 4)
    entries = [longs(273, strip_at) if entry[0] == 273 else entry for entry in entries]
    directory = struct.pack("<H", len(entries))
    outside = b""
    for tag, kind, value in entries:
        if len(value) <= 4:
            field = value.ljust(4, b"\0")
        else:
            field = struct.pack("<I", values_at + len(outside))
            outside += value.ljust(even(len(value)), b"\0")
        directory += struct.pack("<HHI", tag, kind, len(value) // TYPE_WIDTHS[kind]) + field
    directory += struct.pack("<I", next_ifd_offset)
    return directory + outside + strip.ljust(even(len(strip)), b"\0")


def tiff(ifds, last_next_ifd_offset=0):
    data = b"II*\0" + struct.pack("<I", 8)
    for index, (entries, strip) in enumerate(ifds):
        start = len(data)
        last = index + 1 == len(ifds)
        next_ifd_offset = last_next_ifd_offset if last else start + len(ifd_bytes(start, entries, strip, 0))
        data += ifd_bytes(start, entries, strip, next_ifd_offset)
    return data


def first_ifd_at_end_without_next_offset(data):
    entry_count = struct.unpack_from("<H", data, 8)[0]
    directory = data[8 : 8 + 2 + 12 * entry_count]
    return data[:4] + struct.pack("<I", len(data)) + data[8:] + directory


def float32_grid(width, height, compression=1, gdal_metadata=None, georeferenced=True, new_subfile_type=0):
    entries = [
        longs(254, new_subfile_type),
        shorts(256, width),
        shorts(257, height),
        shorts(258, 32),
        shorts(259, compression),
        shorts(262, 1),
        shorts(277, 1),
        shorts(278, height),
        shorts(284, 1),
        shorts(339, 3),
    ]
    if georeferenced:
        entries += [
            doubles(33550, 0.25, 0.25, 0.0),
            doubles(33922, 0.0, 0.0, 0.0, 10.0, 50.0, 0.0),
            shorts(34735, 1, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326),
        ]
    if gdal_metadata is not None:
        entries.append(ascii(42112, gdal_metadata))
    return entries


def gdal_metadata(grid_name):
    return f'<GDALMetadata>\n  <Item name="grid_name">{grid_name}</Item>\n</GDALMetadata>\n'


FIRST_GRID_SAMPLES = struct.pack("<4f", 1.5, -2.25, 3.0, 4.75)
FIRST_GRID = (float32_grid(2, 2, gdal_metadata=gdal_metadata("first")), FIRST_GRID_SAMPLES)
# packbits stores a literal run of n bytes as n - 1 followed by the bytes
PACKBITS_SAMPLES = bytes([15]) + FIRST_GRID_SAMPLES
UNGEOREFERENCED_OVERVIEW = (float32_grid(1, 1, georeferenced=False, new_subfile_type=1), struct.pack("<f", 0.5))
THIRD_GRID = (float32_grid(2, 2, gdal_metadata=gdal_metadata("third")), FIRST_GRID_SAMPLES)

FILES = {
    "grid_then_ungeoreferenced_overview.tif": tiff([FIRST_GRID, UNGEOREFERENCED_OVERVIEW]),
    "grid_then_ungeoreferenced_overview_then_grid.tif": tiff([FIRST_GRID, UNGEOREFERENCED_OVERVIEW, THIRD_GRID]),
    "grid_then_packbits_grid.tif": tiff(
        [FIRST_GRID, (float32_grid(2, 2, compression=32773, gdal_metadata=gdal_metadata("second")), PACKBITS_SAMPLES)]
    ),
    "grid_then_malformed_gdal_metadata.tif": tiff(
        [
            FIRST_GRID,
            (float32_grid(2, 2, gdal_metadata='<GDALMetadata>\n  <Item name="grid_name">second'), FIRST_GRID_SAMPLES),
        ]
    ),
    "grid_then_next_ifd_past_end.tif": tiff([FIRST_GRID], last_next_ifd_offset=1_000_000),
    "grid_with_next_ifd_offset_cut_off.tif": first_ifd_at_end_without_next_offset(tiff([FIRST_GRID])),
    "ungeoreferenced_then_grid.tif": tiff(
        [(float32_grid(2, 2, georeferenced=False, gdal_metadata=gdal_metadata("first")), FIRST_GRID_SAMPLES), FIRST_GRID]
    ),
}

for name, data in FILES.items():
    (pathlib.Path(__file__).parent / name).write_bytes(data)
