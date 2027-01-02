"""The address of the SLZB-Ultima3 under test, which every tool here takes from ULTIMA_HOST."""
import os
import sys


def host():
    """The adapter's address; the tool stops when none is given."""
    address = os.environ.get("ULTIMA_HOST")
    if not address:
        sys.exit("ULTIMA_HOST is not set: give the address of your SLZB-Ultima3, "
                 "for example ULTIMA_HOST=192.168.1.20")
    return address
