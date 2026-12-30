"""Degrees to UTM zone 32 metres: the frame Bavaria's survey publishes in.

Shared by `fetch-overture.py`, which has to know which two-kilometre tiles a
window touches, and `bake-city.py`, which has to lay what is in them over an
atlas. Transverse Mercator on GRS80 by the usual series, good to a millimetre
this near the central meridian; not worth a dependency on `pyproj`.

ETRS89 is taken for WGS84. They part by well under a metre, which is inside
the error of the footprints being compared.
"""

import math

A = 6378137.0
F = 1.0 / 298.257222101
E2 = F * (2.0 - F)
EP2 = E2 / (1.0 - E2)
SCALE = 0.9996
MERIDIAN = 9.0


def from_degrees(lat, lon):
    """(easting, northing) in EPSG:25832."""
    p = math.radians(lat)
    sin, cos, t = math.sin(p), math.cos(p), math.tan(p) ** 2
    n = A / math.sqrt(1.0 - E2 * sin * sin)
    c = EP2 * cos * cos
    a = math.radians(lon - MERIDIAN) * cos
    m = A * (
        (1 - E2 / 4 - 3 * E2**2 / 64 - 5 * E2**3 / 256) * p
        - (3 * E2 / 8 + 3 * E2**2 / 32 + 45 * E2**3 / 1024) * math.sin(2 * p)
        + (15 * E2**2 / 256 + 45 * E2**3 / 1024) * math.sin(4 * p)
        - (35 * E2**3 / 3072) * math.sin(6 * p)
    )
    east = 500000.0 + SCALE * n * (
        a + (1 - t + c) * a**3 / 6
        + (5 - 18 * t + t * t + 72 * c - 58 * EP2) * a**5 / 120
    )
    north = SCALE * (m + n * math.tan(p) * (
        a * a / 2 + (5 - t + 9 * c + 4 * c * c) * a**4 / 24
        + (61 - 58 * t + t * t + 600 * c - 330 * EP2) * a**6 / 720
    ))
    return east, north
