# Two parts compiled side by side, then joined.
made.exe: one.o two.o
	gcc one.o two.o -o made.exe
one.o: ../big.c
	gcc -O2 -c ../big.c -o one.o
two.o: two.c
	gcc -O2 -c two.c -o two.o
