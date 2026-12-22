public static class Edited
{
    static int Add(int a, int b)
    {
        int sum = a + b;
        return sum;
    }

    public static void Run()
    {
        for (int i = 0; i < 4; i++)
        {
            int got = Add(i, 10); // @edit
            Console.WriteLine($"got {got}"); // @got
        }
    }
}
