import numpy
from scipy import signal
from scipy.io import wavfile
from common import who, spend
rate = 48000; t = numpy.arange(rate * 60) / rate
clean = signal.sosfiltfilt(signal.butter(8, 500, fs=rate, output="sos"), numpy.sin(2 * numpy.pi * 200 * t) + numpy.random.randn(t.size) * .3)
spend(5); wavfile.write("out/sound.wav", rate, (clean * 20000).astype("int16")); print("seconds", t.size // rate); who()
