using System.Windows.Input;
using UnifiedConsole.Desktop.ViewModels.Pages;
using Wpf.Ui.Abstractions.Controls;

namespace UnifiedConsole.Desktop.Views.Pages;

public partial class BiliPage : INavigableView<BiliViewModel>
{
    public BiliViewModel ViewModel { get; }

    public BiliPage(BiliViewModel viewModel)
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
            _ = ViewModel.SearchAsync();
        }
    }
}
