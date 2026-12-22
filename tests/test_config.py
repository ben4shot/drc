"""Cada opción de los ficheros de configuración la lee el código: nada de ajustes que no hacen nada."""
import re
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent
CONFS = [REPO / "config" / "drc.conf.example", *sorted((REPO / "config" / "platforms").glob("*.conf")),
         *sorted((REPO / "config" / "examples").glob("pc-*.conf"))]


def _codigo():
    carpetas = ("rust/drcd/src", "rust/drcd/csrc", "rust/drc-canal/src", "libdrc/src", "libdrc/include", "src")
    fuentes = [p for c in carpetas for p in (REPO / c).rglob("*") if p.suffix in (".rs", ".c", ".cpp", ".h")]
    fuentes.append(REPO / "drchost" / "patch_x264_drc.py")
    return "\n".join(p.read_text(errors="replace") for p in fuentes)


@pytest.mark.parametrize("conf", CONFS, ids=lambda p: p.name)
def test_cada_opcion_la_usa_el_codigo(conf):
    claves = set(re.findall(r"(?m)^#?([A-Z][A-Z0-9_]+)=", conf.read_text()))
    codigo = _codigo()
    assert claves and not [k for k in sorted(claves) if not re.search(rf"\b{k}\b", codigo)]
