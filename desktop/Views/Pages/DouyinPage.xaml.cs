using System.Windows;
using System.Windows.Input;
using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.ViewModels.Pages;
using Wpf.Ui.Abstractions.Controls;

namespace UnifiedConsole.Desktop.Views.Pages;

public partial class DouyinPage : INavigableView<DouyinViewModel>
{
    public DouyinViewModel ViewModel { get; }

    public DouyinPage(DouyinViewModel viewModel)
    {
        ViewModel = viewModel;
        DataContext = this;
        InitializeComponent();

        Loaded += async (_, _) => await ViewModel.InitializeAsync();
    }

    private void SearchBox_KeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter)
        {
            _ = ViewModel.SearchVideoAsync();
        }
    }

    private void Switch_Click(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement fe && fe.DataContext is DouyinSwitchItem item)
        {
            _ = ViewModel.ToggleSwitchAsync(item);
        }
    }
}
