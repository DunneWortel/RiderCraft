// What the tests in `live.rs` debug. A line is found by the name after `@`.
using System.Diagnostics;

public enum Color { Red, Green }

[DebuggerDisplay("Money {Amount} {Unit}")]
public class Money { public int Amount = 5; public string Unit = "EUR"; }

public record Person(string Name, int Age);

public struct Metres(double value)
{
    public double Value = value;
    public static implicit operator Metres(int whole) => new(whole);
    public static explicit operator int(Metres of) => (int)of.Value;
}

public class Calls
{
    public List<int> Seen { get; } = new();
    public Dictionary<string, int> Named { get; } = new();
    public Person? Who { get; set; }
    public (int Low, int High) Limits() => (1, 9);
    public static T Same<T>(T x) => x;
    public static string Kind<T>() => typeof(T).Name;
    public static bool Halve(int x, out int half) { half = x / 2; return x % 2 == 0; }
    public static void Raise(ref int x, int by = 10) => x += by;
    public static string Tell(string what, int times = 2, string end = "!") => string.Concat(Enumerable.Repeat(what, times)) + end;
    public static int Total(IEnumerable<int> all) => all.Sum();
}

public static class More
{
    public static string Twice(this string text) => text + text;
    extension(Person of) { public string Label => of.Name + of.Age; }
}

public class Shop(string title)
{
    public int Sold { get; set; } = 3;
    public static int Shops = 1;

    public int Look()
    {
        int n = title.Length;
        return n; // @primary
    }
}

public static class Program
{
    static void Read()
    {
        Console.Write("name? ");
        var name = Console.ReadLine();
        Console.WriteLine($"Hello {name} €"); // @read
    }

    public static async Task<int> Main(string[] args)
    {
        switch (args[0])
        {
            case "values": Values(); break;
            case "steps": Steps(); break;
            case "loop": Loop(); break;
            case "log": Logs(); break;
            case "async": Console.WriteLine(await Outer(1)); break; // @main
            case "twice": await Task.WhenAll(Twice(1), Twice(2)); break;
            case "quick": Console.WriteLine(await Quick()); break;
            case "asyncthrow": await Fails(); break;
            case "throw": Throws(args[1]); break;
            case "read": Read(); break;
            case "wait": Wait(); break;
            case "tasks": Tasks(); break;
            case "greets": Greets(); break;
            case "edit": Edited.Run(); break; case "again": Edited.Again(); break; case "busy": await Edited.Busy(); break;
        }
        Console.WriteLine("done");
        return 7;
    }

    static void Values()
    {
        var people = new List<Person> { new("Ann", 31), new("Bob", 42) };
        var map = new Dictionary<string, int> { ["one"] = 1, ["two"] = 2 };
        int[] nums = { 3, 4, 5 };
        int[,] grid = { { 1, 2 }, { 3, 4 } };
        int? maybe = 7;
        int? nothing = null;
        float f = 9.9f;
        decimal price = 12.50m;
        var color = Color.Green;
        var money = new Money();
        var pair = (1, "b");
        object boxed = 5;
        var when = new DateTime(2024, 5, 6);
        Func<int, int> twice = x => x * nums.Length;
        (int Id, string Name) named = (4, "d");
        var calls = new Calls();
        var orders = new[] { (Who: "Ann", Sum: 5), (Who: "Bob", Sum: 7), (Who: "Ann", Sum: 6) };
        Console.WriteLine(people.Count + nums.Length + f); // @values
        new Shop("abc").Look();
        GC.KeepAlive((named, calls, orders));
        Console.WriteLine($"{nums[0]} {money.Amount} {maybe} {color} {people[0].Name} {price} {grid[1, 1]}"); // @print
    }

    static int Double(int x)
    {
        return x * 2; // @double
    }

    [DebuggerStepThrough]
    static int Through(int x) => Double(x);

    static IEnumerable<int> Numbers()
    {
        yield return 1; // @yield1
        yield return 2; // @yield2
    }

    static void Steps()
    {
        int a = 1; // @steps
        a = Double(a); // @over
        a = Double(Double(a)); // @into
        a = Through(a); // @through
        foreach (var n in Numbers()) // @foreach
            a += n; // @body
        Array.ForEach(new[] { 1 }, x => a += x); // @lambda
        Console.WriteLine($"a {a}"); // @stepped
    } // @stepsend

    static void Loop()
    {
        for (int i = 0; i < 6; i++)
        {
            Double(i); // @loop
        }
    }

    static int Told(int x)
    {
        Debug.WriteLine("told " + x);
        return x;
    }

    static void Logs()
    {
        Debug.WriteLine("counted");
        Trace.Write("half ");
        Trace.WriteLine("a line", "Sales");
        Debugger.Log(2, "Stock", "é is low\n");
        Told(1); // @log
        Console.WriteLine("printed");
    }

    static async Task<int> Outer(int v)
    {
        int b = await Middle(v) + 1; // @outer
        return b; // @outerafter
    } // @outerend

    static async Task<int> Middle(int v)
    {
        int m = v * 10; // @middle
        m += await Inner(v); // @await
        m += 1; // @after
        return m; // @return
    } // @end

    static async Task<int> Inner(int v)
    {
        await Task.Delay(30); // @delay
        return v + 1; // @inner
    } // @innerend

    static async Task Twice(int v)
    {
        await Task.Delay(v * 20);
        await Task.Delay(60); // @twice
        Console.WriteLine($"twice {v}"); // @twiceafter
    }

    static async Task<int> Quick()
    {
        int q = await Task.FromResult(4); // @quick
        return q; // @quickafter
    }

    static async Task Fails()
    {
        await Task.Delay(10);
        throw new InvalidOperationException("later"); // @fails
    }

    static void Throws(string how)
    {
        try
        {
            if (how == "caught") throw new InvalidOperationException("boom", new Exception("inner")); // @caught
            if (how == "framework") int.Parse("x"); // @framework
        }
        catch (Exception e)
        {
            Console.WriteLine(e.Message); // @catch
        }
        if (how == "user") Task.Run(() => throw new InvalidOperationException("user")).ContinueWith(_ => { }).Wait(); // @user
        if (how == "never") new Thread(() => throw new InvalidOperationException("never")).Start(); // @never
    }

    static void Tasks()
    {
        var gate = new ManualResetEventSlim();
        var source = new TaskCompletionSource();
        var blocked = Task.Factory.StartNew(() => gate.Wait(), TaskCreationOptions.LongRunning); // @blocks
        var awaiting = Waits(source.Task);
        var created = new Task(() => Double(1)); // @created
        var parent = Task.Factory.StartNew(() =>
        {
            Task.Factory.StartNew(() => Rests(gate), TaskCreationOptions.LongRunning | TaskCreationOptions.AttachedToParent);
        });
        var over = Task.Run(() => Double(2));
        over.Wait();
        while (blocked.Status != TaskStatus.Running) Thread.Sleep(5);
        Thread.Sleep(100);
        int[] nums = { 1, 2, 258 };
        Console.WriteLine($"{blocked.Id} {created.Id} {nums[2]}"); // @tasks
        Console.WriteLine(nums[2]); // @changed
        gate.Set();
        source.SetResult();
        Task.WaitAll(blocked, awaiting, parent);
    }

    static void Rests(ManualResetEventSlim until) => until.Wait();

    static async Task Waits(Task until)
    {
        await until; // @waits
        Console.WriteLine("waited");
    }

    /// Does what a test host does that is to be debugged.
    static void Greets()
    {
        Console.WriteLine("waiting");
        while (!System.Diagnostics.Debugger.IsAttached) Thread.Sleep(50);
        System.Diagnostics.Debugger.Break();
        Double(8); // @greeted
    }

    static void Wait()
    {
        Thread.CurrentThread.Name = "waiter";
        Console.WriteLine("waiting");
        for (int i = 0; i < 600; i++)
        {
            Thread.Sleep(50); // @wait
        }
    }
}
