import joblib
from sklearn.datasets import make_classification
from sklearn.ensemble import RandomForestClassifier
from common import who
x, y = make_classification(20000, 40, n_informative=20, random_state=1)
model = RandomForestClassifier(400, random_state=1).fit(x[:15000], y[:15000])
print("good", model.score(x[15000:], y[15000:]) > .9); joblib.dump(model, "out/forest.model"); who()
