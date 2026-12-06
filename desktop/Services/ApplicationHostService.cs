using Microsoft.Extensions.Hosting;
using UnifiedConsole.Desktop.Views.Windows;
using Wpf.Ui;

namespace UnifiedConsole.Desktop.Services;

public sealed class ApplicationHostService : IHostedService
{
    private readonly IServiceProvider _serviceProvider;
    private readonly BackendProcessHost _backendHost;
    private INavigationWindow? _navigationWindow;

    public ApplicationHostService(IServiceProvider serviceProvider, BackendProcessHost backendHost)
    {
        _serviceProvider = serviceProvider;
        _backendHost = backendHost;
    }

    public Task StartAsync(CancellationToken cancellationToken)
    {
        HandleActivation();
        return Task.CompletedTask;
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;

    private void HandleActivation()
    {
        if (!Application.Current.Windows.OfType<MainWindow>().Any())
        {
            _navigationWindow = (INavigationWindow)_serviceProvider.GetService(typeof(INavigationWindow))!;
            _navigationWindow.ShowWindow();
            // Open directly on the Discord-style Office chat window!
            _navigationWindow.Navigate(typeof(Views.Pages.OfficePage));

            // Launch backend child process AFTER the frontend window is open.
            _ = _backendHost.InitializeOnUiLaunchAsync();
        }
    }
}
