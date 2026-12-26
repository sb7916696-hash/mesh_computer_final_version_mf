"""Asks for a name, and says which laptop asked."""
import socket
import sys

name = input("Type your name and press Enter: ").strip()
print(f"Hello {name}, from {socket.gethostname()}")
sys.exit(0 if name else 1)
