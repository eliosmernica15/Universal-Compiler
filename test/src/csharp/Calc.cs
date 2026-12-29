using System;

public static class Calc
{
    public const double Scale = 2.5;

    public static int Add(int a, int b)
    {
        return a + b;
    }

    public static int Fib(int n)
    {
        int a = 0;
        int b = 1;
        int i = 0;
        while (i < n)
        {
            int next = a + b;
            a = b;
            b = next;
            i++;
        }
        return a;
    }

    public static double Area(double w, double h)
    {
        return w * h * Scale;
    }

    public static int Classify(int x)
    {
        if (x > 0) { return 1; }
        else if (x < 0) { return -1; }
        return 0;
    }

    public static int SumTo(int n)
    {
        int t = 0;
        for (int i = 1; i <= n; i++) { t += i; }
        return t;
    }

    public static int Total(int n)
    {
        int sum = 0;
        int i = 1;
        while (i <= n)
        {
            sum += i;
            i++;
        }
        return sum;
    }

    public static int Rem(int a, int b)
    {
        return a % b;
    }

    public static int Run(int start, int step)
    {
        return Calc.Add(Calc.Add(start, step), step);
    }

    public static int IsBig(int n) => n > 100 ? 1 : 0;

    public static string Greet(string name)
    {
        return name;
    }

    public static string Shout(string name)
    {
        return name + "!";
    }
}
