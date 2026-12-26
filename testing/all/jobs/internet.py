import urllib.request
from common import who, spend
spend(6); print("status", urllib.request.urlopen("https://example.com", timeout=20).status); who()
