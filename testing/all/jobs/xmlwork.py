import xml.etree.ElementTree as tree
from common import who, spend
root = tree.Element("r"); [tree.SubElement(root, "i", n=str(n)) for n in range(400000)]
tree.ElementTree(root).write("out/big.xml"); spend(4)
print("items", len(tree.parse("out/big.xml").getroot().findall("i"))); who()
