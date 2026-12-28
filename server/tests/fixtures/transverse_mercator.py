# /// script
# requires-python = ">=3.11"
# dependencies = ["mpmath==1.3.0"]
# ///
"""Regenerates transverse_mercator.csv: uv run transverse_mercator.py > transverse_mercator.csv

Computes the projection from its definition rather than from the series that
implementations use, so the vectors are an independent check of them: northing
and easting are the real and imaginary part of the meridian arc length,
continued to a complex latitude whose isometric latitude is psi + i * lambda.
"""

from mpmath import asinh, atan, atanh, cos, mp, mpc, mpf, quad, radians, sin, sinh, sqrt, tan

mp.dps = 40

A = mpf(6378137)
F = 1 / mpf("298.257223563")
E2 = F * (2 - F)
E = sqrt(E2)

# name: central meridian, scale factor, false easting, false northing
PROJECTIONS = {
    "utm-31n": ("3", "0.9996", "500000", "0"),
    "unit-scale": ("0", "1", "0", "0"),
    "negative-origin": ("33", "0.9996", "-99517", "-4998115"),
    "antimeridian": ("177", "0.9996", "500000", "10000000"),
}
LATITUDES = ["-80", "-33.25", "0", "0.001", "41.6", "45", "69.05", "84"]
LONGITUDE_OFFSETS = ["-30", "-7.5", "-0.0001", "0", "3", "12.125", "30"]


def isometric(phi):
    return asinh(tan(phi)) - E * atanh(E * sin(phi))


def complex_latitude(target):
    phi = atan(sinh(target))
    for _ in range(50):
        slope = (1 - E2) / ((1 - E2 * sin(phi) ** 2) * cos(phi))
        step = (isometric(phi) - target) / slope
        phi -= step
        if abs(step) < mpf(10) ** -35:
            return phi
    raise ArithmeticError(f"no convergence for {target}")


def meridian_arc(phi):
    return A * (1 - E2) * quad(lambda t: phi / (1 - E2 * sin(t * phi) ** 2) ** mpf("1.5"), [0, 1])


def project(latitude, offset, scale, easting, northing):
    target = mpc(isometric(radians(mpf(latitude))), radians(mpf(offset)))
    arc = mpf(scale) * meridian_arc(complex_latitude(target))
    return mpf(easting) + arc.imag, mpf(northing) + arc.real


def wrap(longitude):
    return (longitude + 180) % 360 - 180


print(
    "projection,central_meridian_degrees,scale_factor,false_easting_meters,"
    "false_northing_meters,latitude_degrees,longitude_degrees,x_meters,y_meters"
)
for name, (meridian, scale, easting, northing) in PROJECTIONS.items():
    for latitude in LATITUDES:
        for offset in LONGITUDE_OFFSETS:
            x, y = project(latitude, offset, scale, easting, northing)
            longitude = mp.nstr(wrap(mpf(meridian) + mpf(offset)), 12)
            print(
                name, meridian, scale, easting, northing, latitude, longitude,
                f"{float(x):.9f}", f"{float(y):.9f}", sep=",",
            )
