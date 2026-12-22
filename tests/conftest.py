"""Configuración de pytest.

Las pruebas cuyo nombre termina en `_on_rpi4` son de hardware: se conectan por ssh a una Raspberry Pi
(DRC_TEST_HOST=usuario@host) y se saltan si no está definida. El resto corre en cualquier equipo.
"""
import os

import pytest

TARGET_HOST = os.environ.get("DRC_TEST_HOST", "")


def pytest_collection_modifyitems(config, items):
    if TARGET_HOST:
        return
    skip = pytest.mark.skip(reason="prueba de hardware: define DRC_TEST_HOST=usuario@host de una Raspberry Pi")
    for item in items:
        if item.name.endswith("_on_rpi4") or "on_rpi4" in item.name:
            item.add_marker(skip)
