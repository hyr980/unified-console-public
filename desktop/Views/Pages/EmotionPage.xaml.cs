using UnifiedConsole.Desktop.ViewModels.Pages;
using Wpf.Ui.Abstractions.Controls;

namespace UnifiedConsole.Desktop.Views.Pages;

public partial class EmotionPage : INavigableView<EmotionViewModel>
{
    public EmotionViewModel ViewModel { get; }

    public EmotionPage(EmotionViewModel viewModel)
    {
        ViewModel = viewModel;
        DataContext = this;
        InitializeComponent();

        Loaded += async (_, _) => await ViewModel.InitializeAsync();
    }
}
