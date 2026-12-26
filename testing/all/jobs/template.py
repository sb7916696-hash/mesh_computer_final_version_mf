# HTML pages from a template, the way Jinja, ERB, Twig and the like work.
import string
from common import who, spend
page = string.Template("<li>$n: $square</li>\n")
with open("out/page.html", "w") as f: f.writelines(page.substitute(n=n, square=n * n) for n in range(400000))
spend(5); print("page made"); who()
