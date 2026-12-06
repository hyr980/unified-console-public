using UnifiedConsole.Desktop.Views.Pages;
using Wpf.Ui.Controls;

namespace UnifiedConsole.Desktop.ViewModels.Windows;

public partial class MainWindowViewModel : ObservableObject
{
    [ObservableProperty]
    private string _applicationTitle = "统一控制台 4.0";

    [ObservableProperty]
    private ObservableCollection<object> _menuItems =
    [
        new NavigationViewItem
        {
            Content = "办公室",
            Icon = new SymbolIcon { Symbol = SymbolRegular.Chat24 },
            TargetPageType = typeof(OfficePage)
        },
        new NavigationViewItem
        {
            Content = "记忆库",
            Icon = new SymbolIcon { Symbol = SymbolRegular.BookDatabase24 },
            TargetPageType = typeof(MemoryPage)
        },
        new NavigationViewItem
        {
            Content = "B 站",
            Icon = new SymbolIcon { Symbol = SymbolRegular.Video24 },
            TargetPageType = typeof(BiliPage)
        },
        new NavigationViewItem
        {
            Content = "抖音",
            Icon = new SymbolIcon { Symbol = SymbolRegular.MusicNote224 },
            TargetPageType = typeof(DouyinPage)
        },
        new NavigationViewItem
        {
            Content = "终端与日志",
            Icon = new SymbolIcon { Symbol = SymbolRegular.WindowConsole20 },
            TargetPageType = typeof(LogsPage)
        }
    ];

    [ObservableProperty]
    private ObservableCollection<object> _footerMenuItems =
    [
        new NavigationViewItem
        {
            Content = "设置",
            Icon = new SymbolIcon { Symbol = SymbolRegular.Settings24 },
            TargetPageType = typeof(SettingsPage)
        }
    ];
}
