using Wpf.Ui;

namespace UnifiedConsole.Desktop.Services;

public sealed class NavigationContextService
{
    private readonly INavigationService _navigationService;

    public string? SelectedAgentId { get; set; }
    public string? RequestedMemoryTab { get; set; }
    public string? RequestedOfficeMemberId { get; set; }

    public event Action<string>? AgentSelectionChanged;
    public event Action<string>? OfficeMemberRequested;

    public NavigationContextService(INavigationService navigationService)
    {
        _navigationService = navigationService;
    }

    public void NavigateToAgentMemory(string agentId, Type memoryPageType)
    {
        SelectedAgentId = agentId;
        RequestedMemoryTab = "permanent";
        AgentSelectionChanged?.Invoke(agentId);
        _navigationService.Navigate(memoryPageType);
    }

    public void NavigateToAgentEmotion(string agentId, Type emotionPageType)
    {
        SelectedAgentId = agentId;
        AgentSelectionChanged?.Invoke(agentId);
        _navigationService.Navigate(emotionPageType);
    }

    public void NavigateToOfficeMember(string agentId, Type officePageType)
    {
        RequestedOfficeMemberId = agentId;
        OfficeMemberRequested?.Invoke(agentId);
        _navigationService.Navigate(officePageType);
    }

    public void NavigateToPage(Type pageType)
    {
        _navigationService.Navigate(pageType);
    }
}
