using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using UnifiedConsole.Desktop.ViewModels.Pages;
using Wpf.Ui.Abstractions.Controls;

namespace UnifiedConsole.Desktop.Views.Pages;

public partial class LogsPage : INavigableView<LogsViewModel>
{
    private readonly DispatcherTimer _timer;
    private ScrollViewer? _scrollViewer;

    public LogsViewModel ViewModel { get; }

    public LogsPage(LogsViewModel viewModel)
    {
        ViewModel = viewModel;
        DataContext = this;
        InitializeComponent();

        _timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(1.5) };
        _timer.Tick += async (_, _) => await ViewModel.PollAsync();

        ViewModel.LinesAppended += OnLinesAppended;
        ViewModel.TerminalAppended += OnTerminalAppended;

        Loaded += async (_, _) =>
        {
            AttachScrollWatcher();
            await ViewModel.PollAsync();
            OnTerminalAppended();
            _timer.Start();
        };
        Unloaded += (_, _) => _timer.Stop();
    }

    private async void CommandBox_OnKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter)
        {
            e.Handled = true;
            await ViewModel.RunCommandAsync();
        }
    }

    private void AttachScrollWatcher()
    {
        if (_scrollViewer is not null) return;
        _scrollViewer = FindScrollViewer(LogListBox);
        if (_scrollViewer is not null)
        {
            _scrollViewer.ScrollChanged += (_, e) =>
            {
                if (e.VerticalChange < 0 && _scrollViewer.VerticalOffset + _scrollViewer.ViewportHeight < _scrollViewer.ExtentHeight - 24)
                {
                    ViewModel.AutoFollow = false;
                }
            };
        }
    }

    private void OnLinesAppended()
    {
        if (!ViewModel.AutoFollow || ViewModel.FilteredLines.Count == 0) return;
        Dispatcher.BeginInvoke(() =>
        {
            LogListBox.ScrollIntoView(ViewModel.FilteredLines[^1]);
        }, DispatcherPriority.Background);
    }

    private void OnTerminalAppended()
    {
        if (ViewModel.TerminalLines.Count == 0) return;
        Dispatcher.BeginInvoke(() =>
        {
            TerminalListBox.ScrollIntoView(ViewModel.TerminalLines[^1]);
        }, DispatcherPriority.Background);
    }

    private static ScrollViewer? FindScrollViewer(DependencyObject root)
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(root); i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is ScrollViewer sv) return sv;
            var found = FindScrollViewer(child);
            if (found is not null) return found;
        }
        return null;
    }
}
