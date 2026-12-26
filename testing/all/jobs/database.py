import os, sqlite3
from common import who
if os.path.exists("out/shop.db"): os.remove("out/shop.db")
db = sqlite3.connect("out/shop.db")
db.execute("create table sales(id integer primary key, item int, price int)")
db.executemany("insert into sales(item, price) values(?, ?)", ((n % 1000, n % 97) for n in range(4_000_000)))
db.execute("create index by_item on sales(item)"); db.commit()
print("rows", db.execute("select count(*) from sales").fetchone()[0], "sum", db.execute("select sum(price) from sales").fetchone()[0])
db.close(); who()
