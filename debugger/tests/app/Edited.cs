public static class Edited
{
    static int Add(int a, int b)
    {
        int sum = a + b;
        return sum;
    }

    static string More(int n)
    {
        return "";
    }

    static async Task<int> Slow(int n)
    {
        int twice = n * 2;
        await Task.Delay(1);
        return twice; // @slow
    }

    public static void Run()
    {
        for (int i = 0; i < 20; i++)
        {
            int got = Add(i, 10); // @edit
            Console.WriteLine($"got {got} {More(i)}"); // @got
            int slow = Slow(i).Result;
            Console.WriteLine($"slow {slow}"); // @end
        }
    }
}

public class Holder
{
    public int Size = 3;

    public string Show(IEnumerable<int> all) => string.Join(",", all.Where(n => n < Size));
}
