using System.ComponentModel;
using System.Windows.Media;
using UnifiedConsole.Desktop.Services;
using UnifiedConsole.Desktop.ViewModels.Windows;
using Wpf.Ui;
using Wpf.Ui.Abstractions;
using Wpf.Ui.Appearance;
using Wpf.Ui.Controls;
using Wpf.Ui.Tray.Controls;

namespace UnifiedConsole.Desktop.Views.Windows;

public partial class MainWindow : INavigationWindow
{
    private bool _allowRealExit;

    public MainWindowViewModel ViewModel { get; }

    public MainWindow(
        MainWindowViewModel viewModel,
        INavigationViewPageProvider navigationViewPageProvider,
        INavigationService navigationService,
        ConsoleConfigService config)
    {
        ViewModel = viewModel;
        DataContext = this;

        InitializeComponent();

        var theme = config.Current.UseDarkTheme ? ApplicationTheme.Dark : ApplicationTheme.Light;
        ApplicationThemeManager.Apply(theme);
        ApplicationAccentColorManager.Apply(Color.FromRgb(88, 101, 242), theme);

        SetPageService(navigationViewPageProvider);
        navigationService.SetNavigationControl(RootNavigation);
    }

    public INavigationView GetNavigation() => RootNavigation;

    public bool Navigate(Type pageType) => RootNavigation.Navigate(pageType);

    public void SetPageService(INavigationViewPageProvider navigationViewPageProvider)
        => RootNavigation.SetPageProviderService(navigationViewPageProvider);

    public void ShowWindow() => Show();

    public void CloseWindow() => Close();

    public void ShowFromTray()
    {
        Show();
        if (WindowState == WindowState.Minimized)
        {
            WindowState = WindowState.Normal;
        }
        Activate();
    }

    public async Task ForceExitAsync()
    {
        _allowRealExit = true;
        try
        {
            AppNotifyIcon.Unregister();
        }
        catch
        {
            // Ignore tray unregister errors
        }

        if (App.Services.GetService(typeof(BackendProcessHost)) is BackendProcessHost host)
        {
            await host.ShutdownOnWindowCloseAsync();
        }

        Application.Current.Shutdown();
    }

    protected override void OnClosing(CancelEventArgs e)
    {
        if (!_allowRealExit)
        {
            // Hide to system tray so the user can keep using Agents while the backend stays alive.
            e.Cancel = true;
            Hide();
            return;
        }

        base.OnClosing(e);
    }

    private void AppNotifyIcon_OnLeftDoubleClick(NotifyIcon sender, RoutedEventArgs e)
    {
        ShowFromTray();
    }

    private void TrayShow_OnClick(object sender, RoutedEventArgs e)
    {
        ShowFromTray();
    }

    private async void TrayStopBackend_OnClick(object sender, RoutedEventArgs e)
    {
        if (App.Services.GetService(typeof(BackendProcessHost)) is BackendProcessHost host)
        {
            await host.StopBackendAsync();
        }
    }

    private async void TrayExit_OnClick(object sender, RoutedEventArgs e)
    {
        await ForceExitAsync();
    }

    public void SetServiceProvider(IServiceProvider serviceProvider) { }
}
