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

    static int turns;

    static bool Done()
    {
        turns++;
        return false; // @done
    }

    public static void Again()
    {
        Console.WriteLine("ready");
        while (!Done())
        {
            Thread.Sleep(1);
        }
        Outside(3); // @again
        Console.WriteLine("left"); // @left
    }

    static void Outside(int n)
    {
        string text = "outside";
        Inside(n); // @call
        Console.WriteLine(text); // @back
    }

    static void Inside(int n)
    {
        int one = n; // @one
        Console.WriteLine("gone"); // @gone
        Console.WriteLine(one); // @kept
    }

    static T Pick<T>(T one, T other, bool first)
    {
        return first ? one : other;
    }

    static async Task<string> Wait(TaskCompletionSource<int> until)
    {
        string text = "before ";
        int got = await until.Task;
        text += got; // @woke
        return text;
    }

    public static async Task Busy()
    {
        var source = new TaskCompletionSource<int>();
        var waits = Wait(source);
        int from = 1;
        Func<int, int> plus = n =>
        {
            int sum = n + from; // @lambda
            return sum;
        };
        int first = 0; // @first
        int second = plus(1); // @plus
        Console.WriteLine(Pick("one", "other", true)); // @second
        source.SetResult(5);
        Console.WriteLine(await waits + second); // @last
        Console.WriteLine(await Wait(source));
        Console.WriteLine(plus(2));
    }
}

public class Holder
{
    public int Size = 3;

    public string Show(IEnumerable<int> all) => string.Join(",", all.Where(n => n < Size));
}

public class Box<T>
{
    public T? Value;

    public string Tell() => $"{typeof(T).Name}";
}

[System.ComponentModel.Description("old")]
class Told
{
    internal const int Most = 10;

    [Obsolete("gone soon")]
    internal static string Say(int times = 2) => $"{times} {Most} {Level.High:D}";

    internal static IEnumerable<int> Count()
    {
        yield return 1;
    }
}

enum Level { Low = 1, High = 2 }
