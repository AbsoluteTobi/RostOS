#!/usr/bin/env python3
"""Datei LZ4-komprimieren (Block-Format, Groesse vorangestellt) fuer lz4_flex im Kernel.
Aufruf: lz4pack.py EINGABE AUSGABE"""
import sys
import lz4.block
data = open(sys.argv[1], 'rb').read()
open(sys.argv[2], 'wb').write(lz4.block.compress(data, mode='high_compression', compression=12, store_size=True))
