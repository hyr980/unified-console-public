using System.Windows.Input;
using UnifiedConsole.Desktop.Helpers;
using UnifiedConsole.Desktop.Services;
using UnifiedConsole.Desktop.ViewModels.Pages;
using Wpf.Ui.Abstractions.Controls;

namespace UnifiedConsole.Desktop.Views.Pages;

public partial class MemoryPage : INavigableView<MemoryViewModel>
{
    private readonly ConsoleConfigService _config;

    public MemoryViewModel ViewModel { get; }

    public MemoryPage(MemoryViewModel viewModel, ConsoleConfigService config)
    {
        ViewModel = viewModel;
        _config = config;
        DataContext = this;
        InitializeComponent();

        ViewModel.DetailBodyChanged += md => MemoryDetailReader.SetMarkdown(md, _config.Current.UseDarkTheme);
        ViewModel.CatalogMarkdownChanged += md => CatalogPreviewReader.SetMarkdown(md, _config.Current.UseDarkTheme);

        Loaded += async (_, _) => await ViewModel.InitializeAsync();
    }

    private async void SearchBox_OnKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter)
        {
            e.Handled = true;
            await ViewModel.SearchAsync();
        }
    }
}
