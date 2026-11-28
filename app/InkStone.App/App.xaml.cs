using System;
using System.Linq;
using Microsoft.UI.Xaml;
using InkStone.App.Diagnostics;
using InkStone.App.Models;

namespace InkStone.App;

public partial class App : Application
{
    public static MainWindow? MainWindowInstance { get; private set; }
    public static StudioViewModel? SharedViewModel { get; private set; }

    public App()
    {
        InitializeComponent();
        DebugLog.Initialize();
        UnhandledException += OnUnhandledException;
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        bool demoStrokes = Environment.GetCommandLineArgs()
            .Any(a => string.Equals(a, "--demo-strokes", StringComparison.OrdinalIgnoreCase));

        SharedViewModel = new StudioViewModel();
        MainWindowInstance = new MainWindow(SharedViewModel, runDemoStrokes: demoStrokes);
        MainWindowInstance.Closed += (_, _) => DebugLog.Shutdown();
        MainWindowInstance.Activate();
    }

    private void OnUnhandledException(object sender, Microsoft.UI.Xaml.UnhandledExceptionEventArgs e)
    {
        // Keep crash diagnostics clear while avoiding silent swallowing on fatal errors
        System.Diagnostics.Debug.WriteLine($"[InkStone] Unhandled exception: {e.Exception}");
        DebugLog.WriteFatal("App.UnhandledException", e.Exception);
    }
}
